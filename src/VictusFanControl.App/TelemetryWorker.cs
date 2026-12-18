using VictusFanControl.Runtime;
using VictusFanControl.Safety;
using VictusFanControl.Telemetry;

namespace VictusFanControl.App;

internal sealed class TelemetryWorker : IAsyncDisposable
{
    private const int NormalIntervalMs = 1000;
    private const int ResumeSettleMs = 1500;
    private const int HealthySamplesRequired = 3;
    private const int ResumeHealthySamplesRequired = 5;
    private const int RecoveryAfterIncompleteSamples = 3;
    private const int GapThresholdMs = 10_000;
    private const int WatchdogIntervalMs = 500;
    private const int ProductWatchdogMs = 5000;
    // Reserve two seconds for the next acquisition. Normal fast cycles keep
    // their configured pause. Never manufacture a completed sample.
    internal static int PollDelay(int configured, long ageMs, bool product, bool pending)
    {
        if (pending) return 0;
        var normal = Math.Clamp(configured, 500, 1500);
        if (!product) return normal;
        return (int)Math.Clamp(ProductWatchdogMs - 2000L - Math.Max(0, ageMs), 0, normal);
    }
    private static readonly int HealthySnapshotWatchdogMs =
        checked((int)SafetyGate.MaximumTelemetryAge.TotalMilliseconds);
    private const int IdenticalSnapshotFreezeThreshold = 60;
    private const int DuplicateResumeWindowMs = 10_000;

    private readonly string _modulesDirectory;
    private readonly CancellationTokenSource _cts = new();
    private readonly SemaphoreSlim _wake = new(0, 1);
    private readonly SemaphoreSlim _hardwareReadGate = new(1, 1);
    private readonly object _commandGate = new();
    private readonly Func<CancellationToken,ValueTask<TelemetrySnapshot>>? _admissionReadFixture;
    private Action? _disposeReaderFixture;
    private int _freshAdmissionRequested;

    private HardwareTelemetryReader? _reader;
    private Task? _loop;
    private Task? _watchdog;
    private bool _suspended;
    private bool _recoveryRequested = true;
    private bool _resumeValidationActive;
    private string _recoveryReason = "Initial telemetry validation.";
    private long _lastLoopTick = Environment.TickCount64;
    private long _lastCompletedReadTick = Environment.TickCount64;
    private long _logSequence;
    private readonly object _disposeSync = new();
    private Task? _disposeTask;
    private TelemetryShutdownReport? _shutdownReport;
    private TelemetryObserverFailure? _lastObserverFailure;
    private long _observerFailureCount;
    private long _powerEpoch;
    private long _lastAcceptedResumeTick;
    private int _degradedCompleteStreak;
    private int _degradedIncompleteStreak;
    private TelemetrySnapshot? _lastLivenessSnapshot;
    private TelemetrySnapshot? _acknowledgementSnapshot;
    private int _identicalSnapshotStreak;
    private sealed record WorkerProgress(string Phase, long StartedAtMilliseconds);
    private WorkerProgress _progress = new("NotStarted", Environment.TickCount64);
    private void MarkProgress(string phase)
    {
        Volatile.Write(ref _progress,new(phase,Environment.TickCount64));
        RuntimeProgressJournal.Record("Worker."+phase,generation:Interlocked.Read(ref _powerEpoch));
    }

    private object CaptureWatchdogProgress(long ageMilliseconds)
    {
        var tick = Environment.TickCount64;
        var worker = Volatile.Read(ref _progress);
        var reader = _reader?.ReadProgress;
        return new
        {
            capturedUtc = DateTimeOffset.UtcNow,
            lastCompletedReadAgeMilliseconds = ageMilliseconds,
            recentPhases = RuntimeProgressJournal.Capture().TakeLast(24)
                .Select(item => new { item.Phase, ageMs = tick - item.TickMilliseconds }).ToArray(),
            workerPhase = worker.Phase,
            workerPhaseAgeMilliseconds = Math.Max(0, tick - worker.StartedAtMilliseconds),
            readerPhase = reader?.Phase,
            readerPhaseAgeMilliseconds = reader is null ? (long?)null : Math.Max(0, tick - reader.StartedAtMilliseconds),
            scope = "passive-phase-observation;not-proof-of-native-cause;does-not-renew-freshness"
        };
    }

    public TelemetryWorker(string modulesDirectory, Func<CancellationToken,ValueTask<TelemetrySnapshot>>? admissionReadFixture = null)
    {
        _modulesDirectory = modulesDirectory;
        _admissionReadFixture=admissionReadFixture;
        if(admissionReadFixture is not null)_recoveryRequested=false;
        StateMachine = new RuntimeStateMachine();
    }

    public RuntimeStateMachine StateMachine { get; }
    internal bool RecoveryPending => RecoveryRequested();
    internal long LastCompletedReadTick => Interlocked.Read(ref _lastCompletedReadTick);
    internal TelemetryShutdownReport? ShutdownReport => Volatile.Read(ref _shutdownReport);
    internal long ObserverFailureCount => Interlocked.Read(ref _observerFailureCount);
    internal TelemetryObserverFailure? LastObserverFailure => Volatile.Read(ref _lastObserverFailure);

    // Fixtures cannot Start() and never construct a hardware reader.
    internal static TelemetryWorker CreateLifetimeFixture(Task acquisition, Task watchdog, Action disposeReader,
        Action<CancellationToken>? observeLifetime = null)
    {
        var worker = new TelemetryWorker("fixture://lifetime", _ => throw new InvalidOperationException("Lifetime fixture has no reader."));
        worker._loop = acquisition; worker._watchdog = watchdog; worker._disposeReaderFixture = disposeReader;
        observeLifetime?.Invoke(worker._cts.Token);
        return worker;
    }

    private void DisposeReader()
    {
        if (_disposeReaderFixture is not null) _disposeReaderFixture();
        else _reader?.Dispose();
    }

    // Automatic and acknowledgement refresh share one reader and read gate; no second polling loop.
    public Func<bool>? FreshFanAcquisitionRequired { get; set; }
    public Func<int?>? AcquisitionBudgetMilliseconds { get; set; }
    public Func<int>? NormalPollingDelayMilliseconds { get; set; }
    public Func<TelemetrySnapshot, CancellationToken, Task>? SnapshotProcessor { get; set; }
    public bool ProductTelemetryTolerance { get; init; }
    private readonly ProductTelemetryContinuity _continuity = new();

    public event EventHandler<TelemetrySnapshot>? SnapshotAvailable;
    public event EventHandler<string>? DiagnosticsAvailable;
    public event EventHandler<string>? EventLogged;

    // Consume once on the existing loop's next acquisition. Do not wake it into
    // back-to-back RAPL/GetSystemTimes reads or start another polling loop.
    public void RequestAutomaticTelemetry() => Interlocked.Exchange(ref _freshAdmissionRequested,1);

    internal static bool FreshForAutomaticAdmission(TelemetrySnapshot snapshot, DateTimeOffset now) =>
        snapshot.IsComplete && snapshot.RetainedTelemetry is null && now>=snapshot.Timestamp &&
        now-snapshot.Timestamp<TimeSpan.FromSeconds(3) && snapshot.HasFreshControlSensorsAt(now) &&
        snapshot.IsFanTelemetryFreshAt(now,3000);

    // Preparation can wait on a command queue or Guardian. Refresh under the
    // same reader gate before granting authority; no second hardware owner.
    public async ValueTask<TelemetrySnapshot> RefreshForAutomaticAdmissionAsync(CancellationToken cancellationToken)
    {
        using var budget=CancellationTokenSource.CreateLinkedTokenSource(cancellationToken,_cts.Token);
        budget.CancelAfter(TimeSpan.FromSeconds(3));
        var epoch=CurrentPowerEpoch();
        await _hardwareReadGate.WaitAsync(budget.Token).ConfigureAwait(false);
        try
        {
            void Admit()
            {
                budget.Token.ThrowIfCancellationRequested();
                if(IsSuspended()||CurrentPowerEpoch()!=epoch||RecoveryRequested()||StateMachine.State!=SystemState.Healthy||
                    _reader is null && _admissionReadFixture is null)
                    throw new InvalidOperationException("Lectura de entrada Automatic cancelada por estado o energía.");
            }
            Admit(); MarkProgress("AutomaticAdmissionHardwareRead");
            var snapshot=await (_admissionReadFixture?.Invoke(budget.Token)??_reader!.ReadFreshSnapshotAsync(budget.Token)).ConfigureAwait(false);
            if(ProductTelemetryTolerance)snapshot=_continuity.Observe(snapshot);
            Admit();
            if(!FreshForAutomaticAdmission(snapshot,DateTimeOffset.UtcNow))
                throw new InvalidOperationException("La lectura nueva de entrada Automatic no es completa y vigente.");
            TouchCompletedRead();
            return snapshot;
        }
        finally { _hardwareReadGate.Release(); }
    }

    /// <summary>Called only by the in-flight actuation, while the main loop awaits its processor.</summary>
    public async ValueTask<TelemetrySnapshot> RefreshDuringFanAcknowledgementAsync(CancellationToken cancellationToken)
    {
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _cts.Token);
        var epoch = CurrentPowerEpoch();
        MarkProgress("AcknowledgementReadGate");
        await _hardwareReadGate.WaitAsync(linked.Token).ConfigureAwait(false);
        TelemetrySnapshot snapshot;
        try
        {
            linked.Token.ThrowIfCancellationRequested();
            if (IsSuspended() || CurrentPowerEpoch() != epoch || RecoveryRequested() ||
                StateMachine.State != SystemState.Healthy || _reader is null)
                throw new InvalidOperationException("Actuation telemetry refresh refused by lifecycle/recovery fence.");
            MarkProgress("AcknowledgementHardwareRead");
            snapshot = _reader.ReadSnapshotDuringFanAcknowledgement();
            linked.Token.ThrowIfCancellationRequested();
            var now = DateTimeOffset.UtcNow;
            if (IsSuspended() || CurrentPowerEpoch() != epoch || RecoveryRequested() ||
                StateMachine.State != SystemState.Healthy || !snapshot.IsComplete ||
                now < snapshot.Timestamp || now - snapshot.Timestamp > SafetyGate.MaximumTelemetryAge ||
                !snapshot.IsFanTelemetryFreshAt(now))
                throw new InvalidOperationException("Actuation telemetry refresh is incomplete or superseded by lifecycle/recovery.");
            // Only a real, complete acquisition renews the liveness clock.
            TouchCompletedRead();
        }
        finally { _hardwareReadGate.Release(); }
        PublishAcknowledgementSnapshot(snapshot);
        PublishDiagnostics();
        return snapshot;
    }

    internal void PublishAcknowledgementSnapshot(TelemetrySnapshot snapshot)
    {
        _acknowledgementSnapshot = snapshot;
        SnapshotAvailable?.Invoke(this, snapshot);
    }

    internal async Task<TelemetrySnapshot?> ProcessAndPublishSnapshotAsync(
        TelemetrySnapshot snapshot, CancellationToken cancellationToken)
    {
        // Only this sequential worker owns the processor and its ACK callbacks.
        var epoch = CurrentPowerEpoch();
        _acknowledgementSnapshot = null;
        MarkProgress("SnapshotProcessor");
        if (SnapshotProcessor is not null)
            await SnapshotProcessor(snapshot, cancellationToken).ConfigureAwait(false);
        MarkProgress("SnapshotPublication");
        // A power boundary can arrive while mechanical acknowledgement holds
        // the processor. Never publish/count its old epoch after that await.
        if (cancellationToken.IsCancellationRequested || IsSuspended() || CurrentPowerEpoch() != epoch)
            return null;
        if (_acknowledgementSnapshot is { } latest)
            return latest; // Already published; never replay the pre-command epoch.
        SnapshotAvailable?.Invoke(this, snapshot);
        return snapshot;
    }

    public void Start()
    {
        if(_admissionReadFixture is not null)throw new InvalidOperationException("Admission fixture cannot start hardware acquisition.");
        if (_loop is not null)
        {
            return;
        }

        _lastCompletedReadTick = Environment.TickCount64;
        _loop = Task.Run(() => RunAsync(_cts.Token));
        _watchdog = Task.Run(() => WatchdogAsync(_cts.Token));
    }

    public void NotifySuspend(string source)
    {
        lock (_commandGate)
        {
            _suspended = true;
            _reader?.PauseFanTelemetry();
            _powerEpoch++;
            _recoveryRequested = false;
            _resumeValidationActive = false;
            _degradedCompleteStreak = 0;
            _degradedIncompleteStreak = 0;
            _lastCompletedReadTick = Environment.TickCount64;
        }

        StateMachine.Transition(SystemState.Suspending, $"Suspend detected ({source}).");
        Log($"Suspend detected by {source}.");
        StateMachine.Transition(SystemState.Suspended, "Telemetry paused while Windows is suspended.");
        Wake();
    }

    public async ValueTask<bool> WaitForHardwareReadQuiescenceAsync(
        TimeSpan timeout,
        CancellationToken cancellationToken)
    {
        if (timeout <= TimeSpan.Zero)
        {
            throw new ArgumentOutOfRangeException(nameof(timeout));
        }

        using var timeoutCts =
            CancellationTokenSource.CreateLinkedTokenSource(
                cancellationToken);

        timeoutCts.CancelAfter(timeout);

        try
        {
            await _hardwareReadGate.WaitAsync(
                    timeoutCts.Token)
                .ConfigureAwait(false);

            try
            {
                if (_reader is not null)
                    await _reader.WaitForFanTelemetryQuiescenceAsync(timeoutCts.Token).ConfigureAwait(false);
                else
                    await HpWmiFanTelemetryReader.WaitForProductionQuiescenceAsync(timeoutCts.Token).ConfigureAwait(false);
                return true;
            }
            finally
            {
                _hardwareReadGate.Release();
            }
        }
        catch (OperationCanceledException)
            when (!cancellationToken.IsCancellationRequested)
        {
            return false;
        }
    }

    public bool NotifyResume(string source)
    {
        bool accepted;

        lock (_commandGate)
        {
            var nowTick = Environment.TickCount64;
            var wasSuspended = _suspended;
            _suspended = false;
            _lastCompletedReadTick = nowTick;

            // Windows commonly emits PBT_APMRESUMEAUTOMATIC followed by
            // PBT_APMRESUMESUSPEND for the same wake cycle. Coalesce delayed
            // duplicates too, while still accepting a genuinely new wake when
            // a suspend event was observed or the debounce window has elapsed.
            var neverAccepted = _lastAcceptedResumeTick == 0;
            var sinceAccepted = neverAccepted
                ? long.MaxValue
                : unchecked(nowTick - _lastAcceptedResumeTick);

            accepted =
                wasSuspended ||
                (!_resumeValidationActive &&
                 (neverAccepted || sinceAccepted > DuplicateResumeWindowMs));

            if (accepted)
            {
                _lastAcceptedResumeTick = nowTick;
                _powerEpoch++;
                _resumeValidationActive = true;
                _recoveryRequested = true;
                _recoveryReason = $"Resume detected ({source}).";
                _degradedCompleteStreak = 0;
                _degradedIncompleteStreak = 0;
            }
        }

        if (!accepted)
        {
            Log($"Duplicate resume signal coalesced: {source}.");
            return false;
        }

        StateMachine.Transition(SystemState.Resuming, $"Resume detected ({source}).");
        Log($"Resume detected by {source}; telemetry revalidation requested.");
        Wake();
        return true;
    }

    public ValueTask DisposeAsync()
    {
        TaskCompletionSource completion;
        lock (_disposeSync)
        {
            if (_disposeTask is not null) return new(_disposeTask);
            completion = new(TaskCreationOptions.RunContinuationsAsynchronously);
            _disposeTask = completion.Task;
        }
        // The task is reserved before cancellation callbacks can reenter disposal.
        _ = CompleteDisposalAsync(completion);
        return new(completion.Task);
    }

    private async Task CompleteDisposalAsync(TaskCompletionSource completion)
    {
        try { await DisposeCoreAsync().ConfigureAwait(false); completion.TrySetResult(); }
        catch (Exception error) { completion.TrySetException(error); }
    }

    private async Task DisposeCoreAsync()
    {
        var taskFailures = new List<Exception>();
        var cleanupFailures = new List<Exception>();
        void Attempt(Action action) { try { action(); } catch (Exception error) { cleanupFailures.Add(error); } }
        Attempt(_cts.Cancel);
        Attempt(Wake);

        var tasks = new[] { _loop, _watchdog }.Where(task => task is not null).Cast<Task>().ToArray();
        if (tasks.Length > 0)
        {
            try
            {
                await Task.WhenAll(tasks).ConfigureAwait(false);
            }
            catch (Exception)
            {
                // WhenAll has drained every task even when one faulted. Keep
                // fault evidence while continuing independent resource cleanup.
                foreach (var task in tasks.Where(task => task.IsFaulted))
                    taskFailures.AddRange(task.Exception!.Flatten().InnerExceptions);
            }
        }

        var acquired = false;
        try
        {
            // No timeout pretends that an in-flight native reader has returned.
            await _hardwareReadGate.WaitAsync().ConfigureAwait(false); acquired = true;
            DisposeReader(); _reader = null;
        }
        catch (Exception error) { cleanupFailures.Add(error); }
        finally { if (acquired) Attempt(() => _hardwareReadGate.Release()); }
        Attempt(_hardwareReadGate.Dispose);
        Attempt(_wake.Dispose);
        Attempt(_cts.Dispose);
        Volatile.Write(ref _shutdownReport,new(cleanupFailures.Count == 0 && tasks.All(task => task.IsCompleted),
            Array.AsReadOnly(taskFailures.ToArray()),Array.AsReadOnly(cleanupFailures.ToArray())));
        if (taskFailures.Count != 0 || cleanupFailures.Count != 0)
            throw new AggregateException("Telemetry stopped with recorded task/cleanup failures.",taskFailures.Concat(cleanupFailures));
    }

    internal static bool IsPlannedFanReleaseRead(Exception error) => error is WmiFanReadAdmissionPausedException { PlannedRelease:true };

    private async Task RunAsync(CancellationToken cancellationToken)
    {
        while (!cancellationToken.IsCancellationRequested)
        {
            if (IsSuspended())
            {
                await WaitOrWakeAsync(500, cancellationToken).ConfigureAwait(false);
                _lastLoopTick = Environment.TickCount64;
                continue;
            }

            var nowTick = Environment.TickCount64;
            var gap = ObserveLoopTick(nowTick);

            if (gap > GapThresholdMs && !RecoveryRequested())
            {
                RequestRecovery($"Scheduling gap of {gap} ms detected; possible missed resume event.");
                StateMachine.Transition(SystemState.Resuming, "Fallback timer-gap detector triggered.");
                Log($"Fallback resume detector saw a {gap} ms scheduling gap.");
            }

            if (RecoveryRequested())
            {
                await RecoverAndValidateAsync(cancellationToken).ConfigureAwait(false);
                CompleteRecoveryClock(Environment.TickCount64);

                // Recovery validation ends immediately after its final complete
                // snapshot. Reading again on the next loop iteration can happen
                // only milliseconds later; GetSystemTimes is differential and
                // may legitimately produce totalDelta == 0, which appears as a
                // missing cpu_load sample. Discard stale wake permits from the
                // completed power event and guarantee one normal sample period
                // before the next telemetry read.
                DrainWakeSignals();
                await Task.Delay(NormalIntervalMs, cancellationToken).ConfigureAwait(false);
                continue;
            }

            var plannedDeferral = false;
            try
            {
                var readEpoch = CurrentPowerEpoch();

                var snapshot =
                    await ReadSnapshotIfCurrentAsync(
                            readEpoch,
                            cancellationToken)
                        .ConfigureAwait(false);

                if (snapshot is null ||
                    IsSuspended() ||
                    CurrentPowerEpoch() != readEpoch)
                {
                    continue;
                }

                snapshot = await ProcessAndPublishSnapshotAsync(snapshot, cancellationToken).ConfigureAwait(false);
                if (snapshot is null)
                    continue;
                MarkProgress("DiagnosticPublicationAndHealth");
                PublishDiagnostics();
                MarkProgress("SnapshotHealth");

                if (CheckForFrozenSnapshot(snapshot))
                {
                    StateMachine.Transition(
                        SystemState.Degraded,
                        $"Telemetry payload repeated unchanged for {_identicalSnapshotStreak} samples.");
                    Log($"Telemetry freeze guard triggered after {_identicalSnapshotStreak} identical complete snapshots.");
                    ResetFreezeGuard();
                    RequestRecovery("Telemetry payload freeze guard triggered.");
                }
                else
                {
                    HandleNormalSnapshotHealth(snapshot);
                }
            }
            catch (Exception ex) when (IsPlannedFanReleaseRead(ex))
            {
                // Only the native admission denial captured during an explicit GUI release is expected.
                // Do not renew any acquisition/health clock. The unchanged watchdog still detects a real gap.
                Log("Planned GUI fan release deferred one WMI read; acquisition age unchanged.");
                plannedDeferral = true;
            }
            catch (Exception ex)
            {
                _degradedCompleteStreak = 0;
                _degradedIncompleteStreak = RecoveryAfterIncompleteSamples;

                StateMachine.Transition(SystemState.Degraded, $"Telemetry exception: {ex.Message}");
                Log($"Telemetry exception: {ex}");
                RequestRecovery("Telemetry read threw an exception.");
            }

            var pending = AcquisitionBudgetMilliseconds?.Invoke().HasValue == true;
            var configured = pending ? 0 : NormalPollingDelayMilliseconds?.Invoke() ?? NormalIntervalMs;
            var delay = PollDelay(configured, Environment.TickCount64 - LastCompletedReadTick, ProductTelemetryTolerance && !plannedDeferral, pending);
            MarkProgress(delay == 0 ? "ImmediatePoll" : "PollingDelay");
            await WaitOrWakeAsync(delay, cancellationToken).ConfigureAwait(false);
        }
    }

    private async Task WatchdogAsync(CancellationToken cancellationToken)
    {
        while (!cancellationToken.IsCancellationRequested)
        {
            await Task.Delay(WatchdogIntervalMs, cancellationToken).ConfigureAwait(false);
            CheckWatchdog(Environment.TickCount64);
        }
    }

    internal void CheckWatchdog(long nowTick)
    {
        if (IsSuspended() || StateMachine.State != SystemState.Healthy) return;
        var completed = LastCompletedReadTick;
        var ageMs = unchecked(nowTick - completed);
        if (ageMs < (ProductTelemetryTolerance ? ProductWatchdogMs : HealthySnapshotWatchdogMs)) return;
        var progress = CaptureWatchdogProgress(ageMs);
        if (completed != LastCompletedReadTick || IsSuspended() || StateMachine.State != SystemState.Healthy) return;
        // Recovery is mandatory; observers and logging cannot prevent its request.
        RequestRecovery("Telemetry freshness watchdog expired.");
        StateMachine.Transition(SystemState.Degraded,$"Telemetry watchdog expired after {ageMs} ms without a completed read.");
        Log($"Telemetry watchdog expired after {ageMs} ms; recovery requested.");
        Log("TELEMETRY WATCHDOG PROGRESS: " + System.Text.Json.JsonSerializer.Serialize(progress));
    }

    internal long ObserveLoopTick(long now)
    {
        var gap = unchecked(now - _lastLoopTick); _lastLoopTick = now; return gap;
    }

    // Backend cleanup, settling and consecutive validation samples are deliberate work,
    // not a missed resume. Do not renew any sample, watchdog or hardware-authority clock.
    internal void CompleteRecoveryClock(long now) => _lastLoopTick = now;

    private void HandleNormalSnapshotHealth(TelemetrySnapshot snapshot)
    {
        if (snapshot.IsComplete)
        {
            _degradedIncompleteStreak = 0;

            if (StateMachine.State == SystemState.Degraded)
            {
                _degradedCompleteStreak++;
                if (_degradedCompleteStreak >= HealthySamplesRequired)
                {
                    StateMachine.Transition(
                        SystemState.Healthy,
                        $"{HealthySamplesRequired} consecutive complete snapshots after a transient degradation.");
                    Log("Telemetry recovered from a transient degradation without rebuilding the backends.");
                    _degradedCompleteStreak = 0;
                }
            }
            else
            {
                _degradedCompleteStreak = 0;
            }

            return;
        }

        _degradedCompleteStreak = 0;
        _degradedIncompleteStreak++;

        var missing = DescribeMissing(snapshot);

        StateMachine.Transition(
            SystemState.Degraded,
            $"Incomplete telemetry snapshot ({_degradedIncompleteStreak}/{RecoveryAfterIncompleteSamples}): {missing}.");

        if (_degradedIncompleteStreak == 1)
        {
            Log($"Transient telemetry degradation detected; missing={missing}.");
        }

        if (_degradedIncompleteStreak >= RecoveryAfterIncompleteSamples && !ProductTelemetryTolerance)
        {
            Log($"{_degradedIncompleteStreak} consecutive incomplete snapshots; full telemetry recovery requested.");
            RequestRecovery("Repeated incomplete telemetry snapshots.");
        }
    }

    private async Task RecoverAndValidateAsync(CancellationToken cancellationToken)
    {
        string reason;
        long recoveryEpoch;
        lock (_commandGate)
        {
            _recoveryRequested = false;
            reason = _recoveryReason;
            recoveryEpoch = _powerEpoch;
        }

        StateMachine.Transition(SystemState.Recovering, reason);
        Log($"Recovery started: {reason}");

        await _hardwareReadGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            _reader?.Dispose();
            _reader = null;
            _continuity.Reset();
            ResetFreezeGuard();
        }
        finally { _hardwareReadGate.Release(); }

        await Task.Delay(ResumeSettleMs, cancellationToken).ConfigureAwait(false);

        try
        {
            if (IsSuspended() || CurrentPowerEpoch() != recoveryEpoch)
            {
                return;
            }

            // Prime RAPL and GetSystemTimes differential counters. The priming
            // sample is intentionally not considered for health.
            var prime =
                await ReadSnapshotIfCurrentAsync(
                        recoveryEpoch,
                        cancellationToken)
                    .ConfigureAwait(false);

            if (prime is null ||
                IsSuspended() ||
                CurrentPowerEpoch() != recoveryEpoch)
            {
                return;
            }

            _reader!.ResetHealthWindow();
            await Task.Delay(NormalIntervalMs, cancellationToken).ConfigureAwait(false);

            var requiredComplete = _resumeValidationActive
                ? ResumeHealthySamplesRequired
                : HealthySamplesRequired;

            var consecutiveComplete = 0;
            for (var attempt = 1; attempt <= 16 && !cancellationToken.IsCancellationRequested; attempt++)
            {
                if (IsSuspended() || CurrentPowerEpoch() != recoveryEpoch)
                {
                    return;
                }

                var snapshot =
                    await ReadSnapshotIfCurrentAsync(
                            recoveryEpoch,
                            cancellationToken)
                        .ConfigureAwait(false);

                if (snapshot is null ||
                    IsSuspended() ||
                    CurrentPowerEpoch() != recoveryEpoch)
                {
                    return;
                }

                snapshot = await ProcessAndPublishSnapshotAsync(snapshot, cancellationToken).ConfigureAwait(false);
                if (snapshot is null)
                    return;
                PublishDiagnostics();

                if (snapshot.IsComplete && snapshot.RetainedTelemetry is null && snapshot.HasFreshControlSensorsAt(DateTimeOffset.UtcNow))
                {
                    consecutiveComplete++;
                    if (consecutiveComplete >= requiredComplete)
                    {
                        _degradedCompleteStreak = 0;
                        _degradedIncompleteStreak = 0;

                        lock (_commandGate)
                        {
                            _resumeValidationActive = false;
                        }

                        StateMachine.Transition(
                            SystemState.Healthy,
                            $"{requiredComplete} consecutive complete telemetry snapshots.");
                        Log($"Recovery completed; telemetry is healthy after {requiredComplete} complete snapshots.");
                        return;
                    }
                }
                else
                {
                    consecutiveComplete = 0;
                }

                await Task.Delay(NormalIntervalMs, cancellationToken).ConfigureAwait(false);
            }

            StateMachine.Transition(
                SystemState.Degraded,
                $"Telemetry did not produce {requiredComplete} consecutive complete snapshots after recovery.");
            Log("Recovery validation did not reach the healthy criterion.");
            RequestRecovery("Retrying degraded telemetry.");
            await Task.Delay(2000, cancellationToken).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            StateMachine.Transition(SystemState.Faulted, $"Recovery failed: {ex.Message}");
            Log($"Recovery failed: {ex}");
            RequestRecovery("Retrying after recovery failure.");
            await Task.Delay(5000, cancellationToken).ConfigureAwait(false);
        }
    }


    private async ValueTask<TelemetrySnapshot?> ReadSnapshotIfCurrentAsync(
        long expectedPowerEpoch,
        CancellationToken cancellationToken)
    {
        MarkProgress("HardwareReadGate");
        await _hardwareReadGate.WaitAsync(
                cancellationToken)
            .ConfigureAwait(false);

        try
        {
            if (IsSuspended() ||
                CurrentPowerEpoch() != expectedPowerEpoch)
            {
                return null;
            }

            MarkProgress("EnsureReader");
            EnsureReader();
            // Initialization can take time: never hold the lifecycle lock
            // across native backend construction. Fence a newly created reader
            // too if Suspend occurred before it became visible to NotifySuspend.
            lock (_commandGate)
            {
                if (_suspended || _powerEpoch != expectedPowerEpoch)
                {
                    _reader!.PauseFanTelemetry();
                    return null;
                }
            }

            TelemetrySnapshot snapshot;
            MarkProgress("HardwareRead");
            var admissionRead=ProductTelemetryTolerance&&Interlocked.Exchange(ref _freshAdmissionRequested,0)!=0;
            if (admissionRead || !ProductTelemetryTolerance && FreshFanAcquisitionRequired?.Invoke() == true)
            {
                using var budget = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
                var remaining = AcquisitionBudgetMilliseconds?.Invoke();
                if (remaining.HasValue) budget.CancelAfter(Math.Max(0, remaining.Value));
                snapshot = await _reader!.ReadFreshSnapshotAsync(budget.Token).ConfigureAwait(false);
            }
            else
                snapshot = _reader!.ReadSnapshot();

            if (ProductTelemetryTolerance) snapshot = _continuity.Observe(snapshot);
            MarkProgress("HardwareReadComplete");
            TouchCompletedRead();
            return snapshot;
        }
        finally
        {
            _hardwareReadGate.Release();
        }
    }
    private bool CheckForFrozenSnapshot(TelemetrySnapshot snapshot)
    {
        if (!snapshot.IsComplete)
        {
            ResetFreezeGuard();
            return false;
        }

        if (_lastLivenessSnapshot is not null &&
            SameSensorPayload(_lastLivenessSnapshot, snapshot))
        {
            _identicalSnapshotStreak++;
        }
        else
        {
            _lastLivenessSnapshot = snapshot;
            _identicalSnapshotStreak = 1;
        }

        return _identicalSnapshotStreak >= IdenticalSnapshotFreezeThreshold;
    }

    private void ResetFreezeGuard()
    {
        _lastLivenessSnapshot = null;
        _identicalSnapshotStreak = 0;
    }

    private static bool SameSensorPayload(TelemetrySnapshot left, TelemetrySnapshot right) =>
        left.CpuTemperatureC == right.CpuTemperatureC &&
        left.CpuCoreMaxTemperatureC == right.CpuCoreMaxTemperatureC &&
        left.CpuCoreAverageTemperatureC == right.CpuCoreAverageTemperatureC &&
        left.CpuPackagePowerW == right.CpuPackagePowerW &&
        left.CpuLoadPercent == right.CpuLoadPercent &&
        left.GpuTemperatureC == right.GpuTemperatureC &&
        left.GpuPowerW == right.GpuPowerW &&
        left.GpuLoadPercent == right.GpuLoadPercent &&
        left.CpuFanRpm == right.CpuFanRpm &&
        left.GpuFanRpm == right.GpuFanRpm;

    private static string DescribeMissing(TelemetrySnapshot snapshot)
    {
        var missing = new List<string>(9);

        if (!snapshot.CpuTemperatureC.HasValue) missing.Add("cpu_temp");
        if (!snapshot.CpuCoreTelemetryComplete) missing.Add("cpu_core_temps");
        if (!snapshot.CpuPackagePowerW.HasValue) missing.Add("cpu_power");
        if (!snapshot.CpuLoadPercent.HasValue) missing.Add("cpu_load");
        if (!snapshot.GpuTemperatureC.HasValue) missing.Add("gpu_temp");
        if (!snapshot.GpuPowerW.HasValue) missing.Add("gpu_power");
        if (!snapshot.GpuLoadPercent.HasValue) missing.Add("gpu_load");
        if (!snapshot.CpuFanRpm.HasValue) missing.Add("cpu_fan");
        if (!snapshot.GpuFanRpm.HasValue) missing.Add("gpu_fan");

        return missing.Count == 0 ? "unknown" : string.Join(",", missing);
    }

    private void EnsureReader()
    {
        _reader ??= new HardwareTelemetryReader(_modulesDirectory, schedulePeriodicFanReads:true, productTolerance:ProductTelemetryTolerance,
            gpuTelemetryFactory: ProductTelemetryTolerance ? ((name, exact) => new NvmlTelemetryProcessClient(name, exact)) : null);
        if (!_reader.BackendsInitialized && !ProductTelemetryTolerance)
        {
            throw new InvalidOperationException(
                "One or more telemetry backends failed to initialize. " +
                string.Join(" | ", _reader.GetBackendDiagnostics()));
        }
    }

    private bool IsSuspended()
    {
        lock (_commandGate)
        {
            return _suspended;
        }
    }

    private bool RecoveryRequested()
    {
        lock (_commandGate)
        {
            return _recoveryRequested;
        }
    }

    private long CurrentPowerEpoch()
    {
        lock (_commandGate)
        {
            return _powerEpoch;
        }
    }

    private void RequestRecovery(string reason)
    {
        lock (_commandGate)
        {
            _recoveryRequested = true;
            _recoveryReason = reason;
        }

        Wake();
    }

    private void TouchCompletedRead() =>
        Interlocked.Exchange(ref _lastCompletedReadTick, Environment.TickCount64);


    private void DrainWakeSignals()
    {
        while (_wake.Wait(0))
        {
        }
    }

    internal async Task WaitOrWakeAsync(int milliseconds, CancellationToken cancellationToken)
    {
        await _wake.WaitAsync(milliseconds, cancellationToken).ConfigureAwait(false);
    }

    private void PublishDiagnostics()
    {
        if (_reader is null)
        {
            return;
        }

        var lines = _reader.GetBackendDiagnostics()
            .Concat(_reader.GetReadDiagnostics())
            .Concat(_reader.GetHealthSummary());

        DiagnosticsAvailable?.Invoke(this, string.Join(Environment.NewLine, lines));

        foreach (var notice in _reader.DrainFanWmiAcquisitionNotices())
        {
            Log(notice);
        }
    }

    private void Log(string text)
    {
        var sequence = Interlocked.Increment(ref _logSequence);
        var observers = EventLogged;
        if (observers is null) return;
        var line=$"#{sequence:0000}  {DateTime.Now:HH:mm:ss.fff}  {text}";
        foreach (EventHandler<string> observer in observers.GetInvocationList())
        {
            try { observer(this,line); }
            catch (Exception error)
            {
                var message=error.Message;
                Volatile.Write(ref _lastObserverFailure,new("EventLogged",error.GetType().Name,
                    message.Length>512?message[..512]:message,DateTimeOffset.UtcNow));
                Interlocked.Increment(ref _observerFailureCount);
            }
        }
    }

    internal void Wake()
    {
        try { _wake.Release(); }
        catch (SemaphoreFullException) { /* Work is already pending: coalesce this notification. */ }
        catch (ObjectDisposedException) { /* Closing owns the reader; no new work can start. */ }
    }
}
