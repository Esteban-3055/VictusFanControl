using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using VictusFanControl.Performance;

namespace VictusFanControl.PerformanceGuardian;

internal readonly record struct GuardianPowerSourceRuntimeSnapshot(
    bool Active,
    bool CpuEnabled,
    bool GpuEnabled,
    int StartCalls,
    int StopCalls,
    int ListenerRegistrations,
    int NotificationSignals,
    int ReconciliationSignals,
    int DuplicateSignals,
    int CpuDispatchAttempts,
    int GpuDispatchAttempts,
    PerformancePowerSourceKind LastSource,
    string? LastStatus,
    string? LastStopReason,
    string? Failure)
{
    // Preserve the historical failure in diagnostics. Only unresolved work in
    // selected domains (or the shared source) blocks the current session.
    internal string? BlockingFailure {get;init;}=Failure;
    internal bool DomainIsolationKnown {get;init;}
    internal string? SharedFailure {get;init;}
    internal string? CpuFailure {get;init;}
    internal string? GpuFailure {get;init;}
}

internal interface IGuardianPowerSourceRuntime :
    IDisposable
{
    GuardianPowerSourceRuntimeSnapshot Snapshot { get; }

    // Hosts without an active source implementation retain a read-only snapshot.
    T CaptureStatus<T>(Func<GuardianPowerSourceRuntimeSnapshot,T> capture, bool reconcile) => capture(Snapshot);

    PerformanceSourceDispatchResult Prime(
        bool cpuEnabled,
        bool gpuEnabled);

    void ActivateListener();

    void Start(
        bool cpuEnabled,
        bool gpuEnabled);

    void Stop(
        string reason);
}

internal interface IGuardianPowerSourceNotificationListenerFactory
{
    IDisposable Create(
        Action onSignal);
}

/// <summary>
/// Session-scoped AC/Battery notification runtime used by the detached
/// PerformanceGuardian.
///
/// It intentionally owns no CPU RAPL or GPU NVML command transport. The only
/// outputs are the narrow CPU/GPU source-transition sinks supplied by the
/// caller. Step 6E wires recording sinks; a later gate may replace them.
///
/// Ordering is deliberate:
/// explicit session enable -> direct GetSystemPowerStatus prime -> listener
/// registration -> notification -> fresh query -> dedup -> selected sinks.
/// </summary>
internal sealed class GuardianPerformancePowerSourceRuntime :
    IGuardianPowerSourceRuntime, IGuardianConfigurationRuntime
{
    private readonly object _sync =
        new();

    private readonly IPerformancePowerSourceReader _reader;
    private readonly bool _allowEmptySelection;
    private readonly ICpuPowerSourceTransitionSink _cpu;
    private readonly IGpuClockSourceTransitionSink _gpu;
    private readonly IGuardianPowerSourceNotificationListenerFactory
        _listenerFactory;

    private PerformanceSourceTransitionCoordinator? _coordinator;
    private IDisposable? _listener;

    private bool _primed;
    private bool _active;
    private bool _cpuEnabled;
    private bool _gpuEnabled;
    private int _startCalls;
    private int _stopCalls;
    private int _listenerRegistrations;
    private int _notificationSignals;
    private int _reconciliationSignals;
    private int _duplicateSignals;
    private int _cpuDispatchAttempts;
    private int _gpuDispatchAttempts;
    private PerformancePowerSourceKind _lastSource =
        PerformancePowerSourceKind.Unknown;
    private string? _lastStatus;
    private string? _lastStopReason;
    private string? _failure;
    private string? _cpuFailure,_gpuFailure,_sharedFailure;
    private string? BlockingFailureLocked=>_sharedFailure??(_cpuEnabled?_cpuFailure:null)??(_gpuEnabled?_gpuFailure:null);
    private bool _disposed;

    internal GuardianPerformancePowerSourceRuntime(
        IPerformancePowerSourceReader reader,
        ICpuPowerSourceTransitionSink cpu,
        IGpuClockSourceTransitionSink gpu,
        IGuardianPowerSourceNotificationListenerFactory listenerFactory,
        bool allowEmptySelection=false)
    {
        _allowEmptySelection=allowEmptySelection;
        _reader =
            reader ??
            throw new ArgumentNullException(
                nameof(reader));

        _cpu =
            cpu ??
            throw new ArgumentNullException(
                nameof(cpu));

        _gpu =
            gpu ??
            throw new ArgumentNullException(
                nameof(gpu));

        _listenerFactory =
            listenerFactory ??
            throw new ArgumentNullException(
                nameof(listenerFactory));
    }

    public GuardianPowerSourceRuntimeSnapshot Snapshot
    {
        get
        {
            lock (_sync)
            {
                return SnapshotLocked();
            }
        }
    }

    public T CaptureStatus<T>(Func<GuardianPowerSourceRuntimeSnapshot,T> capture, bool reconcile)
    {
        ArgumentNullException.ThrowIfNull(capture);
        ThrowIfDisposed();
        lock (_sync)
        {
            // GUI STATUS may recover a missed Windows notification only inside
            // the explicitly enabled session. Never retry a failed transition
            // or recreate authority after Unknown, Stop or lifecycle release.
            if(reconcile && _active && _sharedFailure is null && _coordinator is not null)
            {
                _reconciliationSignals++;
                ProcessSourceSignalLocked();
            }
            // Capture domain state/configuration under the same fence as both
            // CPU/GPU transitions, then release it before encoding/writing IPC.
            return capture(SnapshotLocked());
        }
    }

    public PerformanceSourceDispatchResult Prime(
        bool cpuEnabled,
        bool gpuEnabled)
    {
        ThrowIfDisposed();

        if (!cpuEnabled &&
            !gpuEnabled && !_allowEmptySelection)
        {
            throw new InvalidOperationException(
                "Performance Guardian source runtime requires at least one explicitly enabled domain.");
        }

        lock (_sync)
        {
            if (_primed ||
                _active ||
                _listener is not null ||
                _coordinator is not null)
            {
                throw new InvalidOperationException(
                    "Performance Guardian source runtime is already primed or active.");
            }

            _startCalls++;

            var coordinator =
                new PerformanceSourceTransitionCoordinator(
                    _reader,
                    _cpu,
                    _gpu);

            // Direct query always precedes both initial hardware Apply and
            // RegisterPowerSettingNotification.
            var prime =
                coordinator.Prime();

            _coordinator =
                coordinator;

            _cpuEnabled =
                cpuEnabled;

            _gpuEnabled =
                gpuEnabled;

            _lastSource =
                prime.Observation.Source;

            _lastStatus =
                prime.Status;

            _failure =
                prime.Observation.Succeeded
                    ? null
                    : prime.Observation.Status;
            _sharedFailure=_failure;

            _primed =
                true;

            return prime;
        }
    }

    public void ExecuteConfigurationUpdate(Action<PerformancePowerSourceKind> update,Func<(bool Cpu,bool Gpu)>? selection=null,
        bool updateCpu=true,bool updateGpu=true)
    {
        ThrowIfDisposed();
        lock (_sync)
        {
            var observed = _reader.Read();
            if (!_active || _sharedFailure is not null || updateCpu&&_cpuFailure is not null || updateGpu&&_gpuFailure is not null || !observed.Succeeded ||
                observed.Source is not (PerformancePowerSourceKind.Ac or PerformancePowerSourceKind.Battery) || observed.Source != _lastSource)
                throw new InvalidOperationException("Source runtime is not ready for an update; wait for confirmed stable AC/Battery.");
            var beforeCpu=_cpuEnabled;var beforeGpu=_gpuEnabled;var succeeded=false;
            try{update(observed.Source);succeeded=true;}
            finally
            {
                if(selection is not null){var domains=selection();_cpuEnabled=domains.Cpu;_gpuEnabled=domains.Gpu;}
                if(succeeded)
                {
                    if(!beforeCpu&&_cpuEnabled)_cpuFailure=null;
                    if(!beforeGpu&&_gpuEnabled)_gpuFailure=null;
                }
            }
            var after = _reader.Read();
            if (!after.Succeeded || after.Source != observed.Source)
                throw new InvalidOperationException("Power source changed during preset update; inspect committed domain values.");
        }
    }

    public void ExecuteDomainRelease(Action release,Func<(bool Cpu,bool Gpu)> selection)
    {
        ThrowIfDisposed();
        lock(_sync)
        {
            // Restoration is serialized with source callbacks, but never
            // requires a new temperature or a known source to withdraw control.
            var succeeded=false;
            try{release();succeeded=true;}finally
            {
                var actual=selection();_cpuEnabled=actual.Cpu;_gpuEnabled=actual.Gpu;
                if(succeeded){if(!_cpuEnabled)_cpuFailure=null;if(!_gpuEnabled)_gpuFailure=null;}
            }
        }
    }
    public void ActivateListener()
    {
        ThrowIfDisposed();

        lock (_sync)
        {
            if (!_primed ||
                _coordinator is null)
            {
                throw new InvalidOperationException(
                    "Performance Guardian source runtime must be primed before listener activation.");
            }

            if (_active ||
                _listener is not null)
            {
                throw new InvalidOperationException(
                    "Performance Guardian source listener is already active.");
            }

            // Domain Apply has already completed before this point. Mark active
            // before registration so an immediate Windows notification cannot
            // be lost between registration and return from the listener factory.
            _active =
                true;

            try
            {
                _listener =
                    _listenerFactory.Create(
                        HandleNotificationSignal);

                _listenerRegistrations++;

                // Close the prime -> initial domain Apply -> listener-register
                // race with one fresh direct query while the callback fence is
                // still held. If the source changed before registration, this
                // performs the missed transition exactly once. A native event
                // queued by registration then observes the new last source and
                // is suppressed as a duplicate.
                _reconciliationSignals++;

                ProcessSourceSignalLocked();
            }
            catch (Exception ex)
            {
                _active =
                    false;

                _failure =
                    ex.ToString();
                _sharedFailure=_failure;

                _lastStatus =
                    "PERFORMANCE_GUARDIAN_SOURCE_LISTENER_START_FAILED";

                throw;
            }
        }
    }

    public void Start(
        bool cpuEnabled,
        bool gpuEnabled)
    {
        _ =
            Prime(
                cpuEnabled,
                gpuEnabled);

        ActivateListener();
    }

    public void Stop(
        string reason)
    {
        ThrowIfDisposed();

        if (string.IsNullOrWhiteSpace(
                reason))
        {
            throw new ArgumentException(
                "Performance Guardian source runtime stop requires a reason.",
                nameof(reason));
        }

        IDisposable? listener;

        lock (_sync)
        {
            if (!_primed &&
                !_active &&
                _listener is null &&
                _coordinator is null)
            {
                return;
            }

            _stopCalls++;

            // Fence notification dispatch before unregistering the window.
            _active =
                false;

            _primed =
                false;

            listener =
                _listener;

            _listener =
                null;

            _coordinator =
                null;

            _cpuEnabled =
                false;

            _gpuEnabled =
                false;

            _lastStopReason =
                reason;

            _lastStatus =
                "PERFORMANCE_GUARDIAN_SOURCE_RUNTIME_STOPPED";
        }

        listener?.Dispose();
    }

    private void HandleNotificationSignal()
    {
        lock (_sync)
        {
            if (!_active ||
                _coordinator is null)
            {
                return;
            }

            _notificationSignals++;

            ProcessSourceSignalLocked();
        }
    }

    private void ProcessSourceSignalLocked()
    {
        if (!_active ||
            _coordinator is null)
        {
            return;
        }

        try
        {
            var result =
                _coordinator.HandleNotificationSignal(
                    _cpuEnabled&&_cpuFailure is null,
                    _gpuEnabled&&_gpuFailure is null);

            _lastSource =
                result.Observation.Source;

            _lastStatus =
                result.Status;

            if (result.DuplicateSuppressed)
                _duplicateSignals++;

            if (result.CpuAttempted)
                _cpuDispatchAttempts++;

            if (result.GpuAttempted)
                _gpuDispatchAttempts++;

            var cpuFailure=result.CpuException??(result.CpuAttempted&&result.CpuResult is{Succeeded:false} cr?
                "CPU_SOURCE_TRANSITION_FAILED: "+cr.Status:null);
            var gpuFailure=result.GpuException??(result.GpuAttempted&&result.GpuResult is{Succeeded:false} gr?
                "GPU_SOURCE_TRANSITION_FAILED: "+gr.Status:null);
            if(cpuFailure is not null)_cpuFailure=cpuFailure;
            if(gpuFailure is not null)_gpuFailure=gpuFailure;
            if(!result.Observation.Succeeded)_sharedFailure=result.Observation.Status;
            if (result.CpuException is not null ||
                result.GpuException is not null)
            {
                _failure =
                    result.CpuException ??
                    result.GpuException;
            }
            else if (result.CpuAttempted &&
                     result.CpuResult.HasValue &&
                     !result.CpuResult.Value.Succeeded)
            {
                _failure =
                    "CPU_SOURCE_TRANSITION_FAILED: " +
                    result.CpuResult.Value.Status;
            }
            else if (result.GpuAttempted &&
                     result.GpuResult.HasValue &&
                     !result.GpuResult.Value.Succeeded)
            {
                _failure =
                    "GPU_SOURCE_TRANSITION_FAILED: " +
                    result.GpuResult.Value.Status;
            }
        }
        catch (Exception ex)
        {
            // A source signal must never unwind through WndProc. Keep the
            // runtime active so a later notification can still be observed,
            // but retain explicit diagnostic evidence.
            _failure =
                ex.ToString();
            _sharedFailure=_failure;

            _lastStatus =
                "PERFORMANCE_GUARDIAN_SOURCE_SIGNAL_FAILED";
        }
    }

    private GuardianPowerSourceRuntimeSnapshot SnapshotLocked() =>
        new(
            Active:
                _active,
            CpuEnabled:
                _cpuEnabled,
            GpuEnabled:
                _gpuEnabled,
            StartCalls:
                _startCalls,
            StopCalls:
                _stopCalls,
            ListenerRegistrations:
                _listenerRegistrations,
            NotificationSignals:
                _notificationSignals,
            ReconciliationSignals:
                _reconciliationSignals,
            DuplicateSignals:
                _duplicateSignals,
            CpuDispatchAttempts:
                _cpuDispatchAttempts,
            GpuDispatchAttempts:
                _gpuDispatchAttempts,
            LastSource:
                _lastSource,
            LastStatus:
                _lastStatus,
            LastStopReason:
                _lastStopReason,
            Failure:
                _failure){BlockingFailure=BlockingFailureLocked,DomainIsolationKnown=true,SharedFailure=_sharedFailure,
                    CpuFailure=_cpuEnabled?_cpuFailure:null,GpuFailure=_gpuEnabled?_gpuFailure:null};

    private void ThrowIfDisposed()
    {
        ObjectDisposedException.ThrowIf(
            _disposed,
            this);
    }

    public void Dispose()
    {
        if (_disposed)
            return;

        if (_active ||
            _listener is not null ||
            _coordinator is not null)
        {
            Stop(
                "RUNTIME_DISPOSE");
        }

        _disposed =
            true;
    }
}

internal sealed class RecordingGuardianCpuSourceTransitionSink :
    ICpuPowerSourceTransitionSink
{
    internal int Calls { get; private set; }

    internal PerformancePowerSourceKind? LastSource { get; private set; }

    internal bool ThrowOnCall { get; set; }

    public CpuPowerPresetTransitionResult HandleConfirmedSourceChange(
        PerformancePowerSourceKind source)
    {
        Calls++;

        LastSource =
            source;

        if (ThrowOnCall)
        {
            throw new IOException(
                "synthetic Guardian CPU recording transition failure");
        }

        return new CpuPowerPresetTransitionResult(
            CpuPowerPresetTransitionDisposition.EnabledPresetSwitched,
            source,
            Slot(source),
            Succeeded: true,
            Status:
                "GUARDIAN_RECORDING_CPU_SOURCE_TRANSITION__ZERO_HARDWARE_IO");
    }

    private static PerformancePresetSlot? Slot(
        PerformancePowerSourceKind source) =>
        source switch
        {
            PerformancePowerSourceKind.Ac =>
                PerformancePresetSlot.Ac,

            PerformancePowerSourceKind.Battery =>
                PerformancePresetSlot.Battery,

            _ => null
        };
}

internal sealed class RecordingGuardianGpuSourceTransitionSink :
    IGpuClockSourceTransitionSink
{
    internal int Calls { get; private set; }

    internal PerformancePowerSourceKind? LastSource { get; private set; }

    internal bool ThrowOnCall { get; set; }

    public GpuClockPresetTransitionResult HandleConfirmedSourceChange(
        PerformancePowerSourceKind source)
    {
        Calls++;

        LastSource =
            source;

        if (ThrowOnCall)
        {
            throw new IOException(
                "synthetic Guardian GPU recording transition failure");
        }

        return new GpuClockPresetTransitionResult(
            GpuClockPresetTransitionDisposition.EnabledPresetSwitched,
            source,
            Slot(source),
            Succeeded: true,
            SessionState:
                GpuClockSessionState.ActiveUnverified,
            Status:
                "GUARDIAN_RECORDING_GPU_SOURCE_TRANSITION__ZERO_HARDWARE_IO");
    }

    private static PerformancePresetSlot? Slot(
        PerformancePowerSourceKind source) =>
        source switch
        {
            PerformancePowerSourceKind.Ac =>
                PerformancePresetSlot.Ac,

            PerformancePowerSourceKind.Battery =>
                PerformancePresetSlot.Battery,

            _ => null
        };
}

/// <summary>
/// Real Windows GUID_ACDC_POWER_SOURCE listener for PerformanceGuardian.
///
/// POWERBROADCAST_SETTING.Data is intentionally ignored. The callback is only a
/// trigger; GuardianPerformancePowerSourceRuntime performs a fresh direct query
/// through PerformanceSourceTransitionCoordinator.
/// </summary>
internal sealed class WindowsGuardianPowerSourceNotificationListenerFactory :
    IGuardianPowerSourceNotificationListenerFactory
{
    public IDisposable Create(
        Action onSignal) =>
        new WindowsGuardianPowerSourceNotificationListener(
            onSignal);
}

internal sealed class WindowsGuardianPowerSourceNotificationListener :
    IDisposable
{
    private const int StartupTimeoutMilliseconds =
        5000;

    private const int StopJoinTimeoutMilliseconds =
        5000;

    private readonly Action _onSignal;
    private readonly ManualResetEventSlim _ready =
        new(initialState: false);

    private readonly Thread _thread;

    private Exception? _startupFailure;
    private IntPtr _windowHandle;
    private bool _disposed;

    internal WindowsGuardianPowerSourceNotificationListener(
        Action onSignal)
    {
        if (!OperatingSystem.IsWindows())
        {
            throw new PlatformNotSupportedException(
                "Performance Guardian power-source notification listener requires Windows.");
        }

        _onSignal =
            onSignal ??
            throw new ArgumentNullException(
                nameof(onSignal));

        _thread =
            new Thread(
                ThreadMain)
            {
                IsBackground =
                    true,

                Name =
                    "VictusFanControl.PerformanceGuardian.PowerSource"
            };

        _thread.SetApartmentState(
            ApartmentState.STA);

        _thread.Start();

        if (!_ready.Wait(
                StartupTimeoutMilliseconds))
        {
            Dispose();

            throw new TimeoutException(
                "Performance Guardian power-source notification listener did not become ready.");
        }

        if (_startupFailure is not null)
        {
            var failure =
                _startupFailure;

            Dispose();

            throw new InvalidOperationException(
                "Performance Guardian power-source notification listener failed during startup.",
                failure);
        }
    }

    private void ThreadMain()
    {
        try
        {
            using var context =
                new ApplicationContext();

            using var window =
                new PowerNotificationWindow(
                    _onSignal,
                    context);

            _windowHandle =
                window.Handle;

            _ready.Set();

            Application.Run(
                context);
        }
        catch (Exception ex)
        {
            _startupFailure =
                ex;

            _ready.Set();
        }
        finally
        {
            _windowHandle =
                IntPtr.Zero;
        }
    }

    public void Dispose()
    {
        if (_disposed)
            return;

        _disposed =
            true;

        var handle =
            _windowHandle;

        if (handle !=
            IntPtr.Zero)
        {
            _ =
                NativeMethods.PostMessage(
                    handle,
                    PowerNotificationWindow.WmGuardianStop,
                    IntPtr.Zero,
                    IntPtr.Zero);
        }

        if (_thread.IsAlive &&
            !_thread.Join(
                StopJoinTimeoutMilliseconds))
        {
            throw new TimeoutException(
                "Performance Guardian power-source listener thread did not stop.");
        }

        _ready.Dispose();
    }

    private sealed class PowerNotificationWindow :
        NativeWindow,
        IDisposable
    {
        internal const int WmGuardianStop =
            0x8001;

        private const int WmPowerBroadcast =
            0x0218;

        private const int PbtPowerSettingChange =
            0x8013;

        private const uint DeviceNotifyWindowHandle =
            0;

        private static readonly Guid GuidAcDcPowerSource =
            new(
                "5D3E9A59-E9D5-4B00-A6BD-FF34FF516548");

        private readonly Action _onSignal;
        private readonly ApplicationContext _context;

        private IntPtr _notificationHandle;

        internal PowerNotificationWindow(
            Action onSignal,
            ApplicationContext context)
        {
            _onSignal =
                onSignal;

            _context =
                context;

            CreateHandle(
                new CreateParams
                {
                    Caption =
                        "VictusFanControl.PerformanceGuardian.PowerNotificationWindow"
                });

            var setting =
                GuidAcDcPowerSource;

            _notificationHandle =
                NativeMethods.RegisterPowerSettingNotification(
                    Handle,
                    ref setting,
                    DeviceNotifyWindowHandle);

            if (_notificationHandle ==
                IntPtr.Zero)
            {
                var error =
                    Marshal.GetLastWin32Error();

                DestroyHandle();

                throw new Win32Exception(
                    error,
                    "RegisterPowerSettingNotification(GUID_ACDC_POWER_SOURCE) failed.");
            }
        }

        protected override void WndProc(
            ref Message message)
        {
            if (message.Msg ==
                WmGuardianStop)
            {
                _context.ExitThread();

                return;
            }

            if (message.Msg ==
                    WmPowerBroadcast &&
                message.WParam.ToInt32() ==
                    PbtPowerSettingChange &&
                message.LParam !=
                    IntPtr.Zero)
            {
                var settingGuid =
                    Marshal.PtrToStructure<Guid>(
                        message.LParam);

                if (settingGuid ==
                    GuidAcDcPowerSource)
                {
                    // Deliberately ignore POWERBROADCAST_SETTING.Data.
                    _onSignal();
                }
            }

            base.WndProc(
                ref message);
        }

        public void Dispose()
        {
            if (_notificationHandle !=
                IntPtr.Zero)
            {
                _ =
                    NativeMethods.UnregisterPowerSettingNotification(
                        _notificationHandle);

                _notificationHandle =
                    IntPtr.Zero;
            }

            if (Handle !=
                IntPtr.Zero)
            {
                DestroyHandle();
            }
        }
    }

    private static class NativeMethods
    {
        [DllImport(
            "user32.dll",
            SetLastError = true)]
        internal static extern IntPtr RegisterPowerSettingNotification(
            IntPtr recipient,
            ref Guid powerSettingGuid,
            uint flags);

        [DllImport(
            "user32.dll",
            SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool UnregisterPowerSettingNotification(
            IntPtr handle);

        [DllImport(
            "user32.dll",
            SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool PostMessage(
            IntPtr hWnd,
            int message,
            IntPtr wParam,
            IntPtr lParam);
    }
}

internal static class PerformanceGuardianPowerSourceRuntimeSelfTest
{
    internal static int Run(
        TextWriter output)
    {
        try
        {
            AtomicStatusCapture(output);
            MissedNotificationAndBatteryStartup(output);
            FailedStatusTransitionCannotRetry(output);
            ReleasedFailureDoesNotBlockPeer(output);
            AcBatteryAcAndDuplicate(output);
            UnknownQueryFailureIsBounded(output);
            CpuFailureDoesNotBlockGpu(output);
            GpuFailureDoesNotRevertCpu(output);
            SelectedDomainsAreHonored(output);

            output.WriteLine(
                "Performance Guardian source runtime self-test: PASS (prime-before-listener, AC/Battery transitions, duplicate suppression, Unknown, independent domain failures, zero hardware I/O).");

            return 0;
        }
        catch (Exception ex)
        {
            output.WriteLine(
                "Performance Guardian source runtime self-test: FAIL - " +
                ex.Message);

            return 1;
        }
    }

    private static void MissedNotificationAndBatteryStartup(TextWriter output)
    {
        foreach(var initial in new[]{PerformancePowerSourceKind.Ac,PerformancePowerSourceKind.Battery})
        {
            var reader=new MutableSourceReader{Source=initial};
            var cpu=new RecordingGuardianCpuSourceTransitionSink();var gpu=new RecordingGuardianGpuSourceTransitionSink();
            var listener=new ManualListenerFactory();
            using IGuardianPowerSourceRuntime runtime=new GuardianPerformancePowerSourceRuntime(reader,cpu,gpu,listener);
            runtime.CaptureStatus(s=>s,true);
            Require(reader.Reads==0&&cpu.Calls==0&&gpu.Calls==0,"Status before enable queried/dispatched source.");
            runtime.Start(true,true);
            Require(runtime.Snapshot.LastSource==initial&&cpu.Calls==0&&gpu.Calls==0,"Battery/AC startup changed its prime or wrote twice.");
            var destination=initial==PerformancePowerSourceKind.Ac?PerformancePowerSourceKind.Battery:PerformancePowerSourceKind.Ac;
            reader.Source=destination;
            var confirmed=runtime.CaptureStatus(s=>s,true); // Deliberately no listener notification.
            Require(confirmed.LastSource==destination&&cpu.LastSource==destination&&gpu.LastSource==destination&&cpu.Calls==1&&gpu.Calls==1,
                "Missed Windows notification left the explicitly enabled Battery/AC profile stale.");
            runtime.CaptureStatus(s=>s,true);listener.Signal();
            Require(cpu.Calls==1&&gpu.Calls==1,"Status plus duplicate notification rewrote the same presets.");
            reader.Source=initial;runtime.CaptureStatus(s=>s,true);
            Require(cpu.Calls==2&&gpu.Calls==2&&runtime.Snapshot.LastSource==initial,"Startup source round trip failed.");
            runtime.Stop("FIXTURE");var reads=reader.Reads;reader.Source=destination;
            runtime.CaptureStatus(s=>s,true);
            Require(reader.Reads==reads&&cpu.Calls==2&&gpu.Calls==2,"Status after Stop reacquired authority.");
        }
        output.WriteLine("PASS source status reconciliation: AC/Battery startup, missing notifications, round trips, duplicate suppression and no authority before enable/after Stop; fake IO.");
    }
    private static void FailedStatusTransitionCannotRetry(TextWriter output)
    {
        var reader=new MutableSourceReader();var cpu=new RecordingGuardianCpuSourceTransitionSink();var gpu=new RecordingGuardianGpuSourceTransitionSink();
        using IGuardianPowerSourceRuntime runtime=new GuardianPerformancePowerSourceRuntime(reader,cpu,gpu,new ManualListenerFactory());
        runtime.Start(true,true);reader.Source=PerformancePowerSourceKind.Battery;gpu.ThrowOnCall=true;
        var failed=runtime.CaptureStatus(s=>s,true);var reads=reader.Reads;
        Require(failed.Failure is not null&&cpu.Calls==1&&gpu.Calls==1,"Partial failure was hidden by status capture.");
        gpu.ThrowOnCall=false;reader.Source=PerformancePowerSourceKind.Ac;var retained=runtime.CaptureStatus(s=>s,true);
        Require(retained.Failure==failed.Failure&&reader.Reads==reads+1&&cpu.Calls==2&&gpu.Calls==1,
            "Status retried a failed transition or erased native failure evidence.");
        int updates=0;
        ((IGuardianConfigurationRuntime)runtime).ExecuteConfigurationUpdate(_=>updates++,null,updateCpu:true,updateGpu:false);
        try{((IGuardianConfigurationRuntime)runtime).ExecuteConfigurationUpdate(_=>updates++,null,false,true);throw new Exception("Failed GPU admitted an update.");}
        catch(InvalidOperationException){}
        Require(updates==1,"A local GPU failure blocked healthy CPU updates or admitted the failed domain.");
        output.WriteLine("PASS source status partial failure: healthy peer reconciles and updates; failed domain is never replayed and evidence remains.");
    }
    private static void ReleasedFailureDoesNotBlockPeer(TextWriter output)
    {
        foreach(var failedCpu in new[]{true,false})
        {
            var reader=new MutableSourceReader();var cpu=new RecordingGuardianCpuSourceTransitionSink();var gpu=new RecordingGuardianGpuSourceTransitionSink();
            var listener=new ManualListenerFactory();using var runtime=new GuardianPerformancePowerSourceRuntime(reader,cpu,gpu,listener);
            runtime.Start(true,true);cpu.ThrowOnCall=failedCpu;gpu.ThrowOnCall=!failedCpu;
            reader.Source=PerformancePowerSourceKind.Battery;listener.Signal();
            var history=runtime.Snapshot.Failure;
            Require(history is not null&&runtime.Snapshot.BlockingFailure is not null,"A selected failed domain lost its fence.");
            var rejected=false;try{runtime.ExecuteConfigurationUpdate(_=>throw new Exception("Must not dispatch"));}catch(InvalidOperationException){rejected=true;}
            Require(rejected,"An unresolved selected domain allowed a configuration write.");
            runtime.ExecuteDomainRelease(()=>{},()=>failedCpu?(false,true):(true,false));
            Require(runtime.Snapshot.Failure==history&&runtime.Snapshot.BlockingFailure is null,"Confirmed withdrawal erased history or retained an unrelated blocking failure.");
            var updated=false;runtime.ExecuteConfigurationUpdate(_=>updated=true,()=>failedCpu?(false,true):(true,false));
            Require(updated,"B09 healthy peer cannot update after confirmed failed-domain withdrawal.");
            // Historical failure remains diagnostic evidence even after a new
            // source signal. The withdrawn domain receives no further callback.
            var cpuCalls=cpu.Calls;var gpuCalls=gpu.Calls;reader.Source=PerformancePowerSourceKind.Ac;runtime.CaptureStatus(s=>s,true);
            Require(runtime.Snapshot.Failure==history&&(failedCpu?cpu.Calls==cpuCalls&&gpu.Calls==gpuCalls+1:
                gpu.Calls==gpuCalls&&cpu.Calls==cpuCalls+1),"Withdrawal retried the failed peer or prevented the healthy source transition.");
        }
        output.WriteLine("PASS B09: confirmed CPU/GPU withdrawal unblocks healthy peer configuration and source changes; failed selection stays fenced and historical evidence retained; fake IO.");
    }
    private static void AtomicStatusCapture(TextWriter output)
    {
        var reader=new MutableSourceReader();var cpu=new RecordingGuardianCpuSourceTransitionSink();var gpu=new RecordingGuardianGpuSourceTransitionSink();
        var listener=new ManualListenerFactory();
        using IGuardianPowerSourceRuntime runtime=new GuardianPerformancePowerSourceRuntime(reader,cpu,gpu,listener);
        runtime.Start(true,true);reader.Source=PerformancePowerSourceKind.Battery;
        Task? signal=null;using var requested=new ManualResetEventSlim();
        var captured=runtime.CaptureStatus(source=>
        {
            var before=cpu.Calls;
            signal=Task.Run(()=>{requested.Set();listener.Signal();});
            Require(requested.Wait(TimeSpan.FromSeconds(5)),"Concurrent source fixture did not start.");
            var interleaved=signal.Wait(TimeSpan.FromMilliseconds(200));
            return (source.LastSource,before,gpu.Calls,interleaved);
        },false);
        Require(signal!.Wait(TimeSpan.FromSeconds(5)),"Concurrent source fixture did not drain.");
        Require(!captured.interleaved&&captured.LastSource==PerformancePowerSourceKind.Ac&&captured.before==0&&captured.Calls==0,
            "A source transition interleaved with domain/status capture.");
        Require(cpu.Calls==1&&gpu.Calls==1&&runtime.Snapshot.LastSource==PerformancePowerSourceKind.Battery,"Source signal was lost after capture.");
        output.WriteLine("PASS atomic source/domain status capture: concurrent notification waits for the complete capture; fake IO.");
    }
    private sealed class MutableSourceReader:IPerformancePowerSourceReader
    {
        internal PerformancePowerSourceKind Source=PerformancePowerSourceKind.Ac;
        internal int Reads;
        public PerformancePowerSourceObservation Read(){Reads++;return Observation(Source,Source==PerformancePowerSourceKind.Ac?(byte)1:(byte)0);}
    }
    private static void AcBatteryAcAndDuplicate(
        TextWriter output)
    {
        var reader =
            new QueuePowerSourceReader(
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Battery,
                    0),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1));

        var cpu =
            new RecordingGuardianCpuSourceTransitionSink();

        var gpu =
            new RecordingGuardianGpuSourceTransitionSink();

        var factory =
            new ManualListenerFactory();

        using var runtime =
            new GuardianPerformancePowerSourceRuntime(
                reader,
                cpu,
                gpu,
                factory);

        var before =
            runtime.Snapshot;

        Require(
            !before.Active &&
            before.ListenerRegistrations == 0 &&
            cpu.Calls == 0 &&
            gpu.Calls == 0,
            "startup without explicit session must own no listener or dispatch authority");

        runtime.Start(
            cpuEnabled: true,
            gpuEnabled: true);

        var primed =
            runtime.Snapshot;

        Require(
            primed.Active &&
            primed.ListenerRegistrations == 1 &&
            primed.LastSource ==
                PerformancePowerSourceKind.Ac &&
            cpu.Calls == 0 &&
            gpu.Calls == 0,
            "explicit Start must prime AC before listener and perform zero startup dispatch");

        factory.Signal();

        var duplicate =
            runtime.Snapshot;

        Require(
            duplicate.DuplicateSignals == 2 &&
            duplicate.CpuDispatchAttempts == 0 &&
            duplicate.GpuDispatchAttempts == 0 &&
            cpu.Calls == 0 &&
            gpu.Calls == 0,
            "initial same-source notification must remain a zero-dispatch duplicate");

        factory.Signal();

        Require(
            cpu.Calls == 1 &&
            gpu.Calls == 1 &&
            cpu.LastSource ==
                PerformancePowerSourceKind.Battery &&
            gpu.LastSource ==
                PerformancePowerSourceKind.Battery,
            "AC to Battery must dispatch exactly once to both recording domains");

        factory.Signal();

        Require(
            cpu.Calls == 2 &&
            gpu.Calls == 2 &&
            cpu.LastSource ==
                PerformancePowerSourceKind.Ac &&
            gpu.LastSource ==
                PerformancePowerSourceKind.Ac,
            "Battery to AC must dispatch exactly once to both recording domains");

        runtime.Stop(
            "SELF_TEST");

        var stopped =
            runtime.Snapshot;

        Require(
            !stopped.Active &&
            stopped.StopCalls == 1 &&
            factory.DisposeCalls == 1,
            "runtime Stop must unregister its listener exactly once");

        output.WriteLine(
            "PASS Guardian source runtime: explicit enable prime -> same-source duplicate -> AC/Battery/AC recording dispatch -> listener stop");
    }

    private static void UnknownQueryFailureIsBounded(
        TextWriter output)
    {
        var reader =
            new QueuePowerSourceReader(
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                QueryFailure(
                    "synthetic query failure 1"),
                QueryFailure(
                    "synthetic query failure 2"));

        var cpu =
            new RecordingGuardianCpuSourceTransitionSink();

        var gpu =
            new RecordingGuardianGpuSourceTransitionSink();

        var factory =
            new ManualListenerFactory();

        using var runtime =
            new GuardianPerformancePowerSourceRuntime(
                reader,
                cpu,
                gpu,
                factory);

        runtime.Start(
            cpuEnabled: true,
            gpuEnabled: true);

        factory.Signal();
        factory.Signal();

        var snapshot =
            runtime.Snapshot;

        Require(
            cpu.Calls == 1 &&
            gpu.Calls == 1 &&
            cpu.LastSource ==
                PerformancePowerSourceKind.Unknown &&
            gpu.LastSource ==
                PerformancePowerSourceKind.Unknown &&
            snapshot.DuplicateSignals == 2,
            "query failure must dispatch Unknown once and suppress repeated Unknown");

        output.WriteLine(
            "PASS Guardian source runtime: query failure dispatches one fail-closed Unknown episode");
    }

    private static void CpuFailureDoesNotBlockGpu(
        TextWriter output)
    {
        var reader =
            new QueuePowerSourceReader(
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Battery,
                    0));

        var cpu =
            new RecordingGuardianCpuSourceTransitionSink
            {
                ThrowOnCall =
                    true
            };

        var gpu =
            new RecordingGuardianGpuSourceTransitionSink();

        var factory =
            new ManualListenerFactory();

        using var runtime =
            new GuardianPerformancePowerSourceRuntime(
                reader,
                cpu,
                gpu,
                factory);

        runtime.Start(
            cpuEnabled: true,
            gpuEnabled: true);

        factory.Signal();

        var snapshot =
            runtime.Snapshot;

        Require(
            cpu.Calls == 1 &&
            gpu.Calls == 1 &&
            snapshot.CpuDispatchAttempts == 1 &&
            snapshot.GpuDispatchAttempts == 1 &&
            snapshot.Failure is not null,
            "CPU recording failure must not block GPU recording dispatch");

        output.WriteLine(
            "PASS Guardian source runtime: CPU recording failure does not block GPU");
    }

    private static void GpuFailureDoesNotRevertCpu(
        TextWriter output)
    {
        var reader =
            new QueuePowerSourceReader(
                Observation(
                    PerformancePowerSourceKind.Battery,
                    0),
                Observation(
                    PerformancePowerSourceKind.Battery,
                    0),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1));

        var cpu =
            new RecordingGuardianCpuSourceTransitionSink();

        var gpu =
            new RecordingGuardianGpuSourceTransitionSink
            {
                ThrowOnCall =
                    true
            };

        var factory =
            new ManualListenerFactory();

        using var runtime =
            new GuardianPerformancePowerSourceRuntime(
                reader,
                cpu,
                gpu,
                factory);

        runtime.Start(
            cpuEnabled: true,
            gpuEnabled: true);

        factory.Signal();

        Require(
            cpu.Calls == 1 &&
            gpu.Calls == 1 &&
            cpu.LastSource ==
                PerformancePowerSourceKind.Ac &&
            runtime.Snapshot.Failure is not null,
            "GPU recording failure must not revert successful CPU recording dispatch");

        output.WriteLine(
            "PASS Guardian source runtime: GPU recording failure does not revert CPU");
    }

    private static void SelectedDomainsAreHonored(
        TextWriter output)
    {
        var reader =
            new QueuePowerSourceReader(
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Ac,
                    1),
                Observation(
                    PerformancePowerSourceKind.Battery,
                    0));

        var cpu =
            new RecordingGuardianCpuSourceTransitionSink();

        var gpu =
            new RecordingGuardianGpuSourceTransitionSink();

        var factory =
            new ManualListenerFactory();

        using var runtime =
            new GuardianPerformancePowerSourceRuntime(
                reader,
                cpu,
                gpu,
                factory);

        runtime.Start(
            cpuEnabled: true,
            gpuEnabled: false);

        factory.Signal();

        var snapshot =
            runtime.Snapshot;

        Require(
            cpu.Calls == 1 &&
            gpu.Calls == 0 &&
            snapshot.CpuDispatchAttempts == 1 &&
            snapshot.GpuDispatchAttempts == 0,
            "explicit CPU-only session must not invoke GPU source sink");

        output.WriteLine(
            "PASS Guardian source runtime: explicit domain selection is preserved across source dispatch");
    }

    private static PerformancePowerSourceObservation Observation(
        PerformancePowerSourceKind source,
        byte raw) =>
        new(
            Succeeded: true,
            Source:
                source,
            RawAcLineStatus:
                raw,
            BatteryPercent:
                50,
            BatteryFlags:
                1,
            Status:
                "SYNTHETIC_CONFIRMED_SOURCE");

    private static PerformancePowerSourceObservation QueryFailure(
        string reason) =>
        new(
            Succeeded: false,
            Source:
                PerformancePowerSourceKind.Unknown,
            RawAcLineStatus: null,
            BatteryPercent: null,
            BatteryFlags: null,
            Status:
                reason);

    private static void Require(
        bool condition,
        string label)
    {
        if (!condition)
            throw new InvalidOperationException(
                label);
    }

    private sealed class QueuePowerSourceReader :
        IPerformancePowerSourceReader
    {
        private readonly Queue<PerformancePowerSourceObservation>
            _observations;

        internal QueuePowerSourceReader(
            params PerformancePowerSourceObservation[] observations)
        {
            _observations =
                new Queue<PerformancePowerSourceObservation>(
                    observations);
        }

        public PerformancePowerSourceObservation Read()
        {
            if (_observations.Count == 0)
            {
                throw new InvalidOperationException(
                    "No synthetic Guardian source observation remains.");
            }

            return _observations.Dequeue();
        }
    }

    private sealed class ManualListenerFactory :
        IGuardianPowerSourceNotificationListenerFactory
    {
        private ManualListener? _listener;

        internal int DisposeCalls { get; private set; }

        public IDisposable Create(
            Action onSignal)
        {
            if (_listener is not null)
            {
                throw new InvalidOperationException(
                    "Synthetic listener already exists.");
            }

            _listener =
                new ManualListener(
                    onSignal,
                    () =>
                    {
                        DisposeCalls++;
                        _listener =
                            null;
                    });

            return _listener;
        }

        internal void Signal()
        {
            (_listener ??
             throw new InvalidOperationException(
                 "Synthetic listener is not registered."))
                .Signal();
        }

        private sealed class ManualListener :
            IDisposable
        {
            private readonly Action _onSignal;
            private readonly Action _onDispose;
            private bool _disposed;

            internal ManualListener(
                Action onSignal,
                Action onDispose)
            {
                _onSignal =
                    onSignal;

                _onDispose =
                    onDispose;
            }

            internal void Signal()
            {
                if (_disposed)
                {
                    throw new ObjectDisposedException(
                        nameof(ManualListener));
                }

                _onSignal();
            }

            public void Dispose()
            {
                if (_disposed)
                    return;

                _disposed =
                    true;

                _onDispose();
            }
        }
    }
}
