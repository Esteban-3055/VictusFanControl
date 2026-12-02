using System.Diagnostics;
using System.IO.Pipes;
using System.Text.Json;
using VictusFanControl.Performance;

namespace VictusFanControl.App;

internal sealed class PerformanceRequestSupersededException() : OperationCanceledException("La solicitud CPU/GPU cambió antes de enviarse.");

internal sealed class PerformanceGuardianClient
{
    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly string _modulePath;
    private readonly Func<ProcessStartInfo, Process?> _startProcess;
    private readonly Func<PerformanceRecoveryPreview> _recoveryPreview;
    private Process? _process;
    private NamedPipeClientStream? _pipe;
    private Guid _nonce;
    private string? _pipeName;
    private int _ownerPid;
    private long _ownerStart;
    private long _guardianStart;
    private long _lastStatusUtcTicks;
    private string? _startupFailure;
    internal PerformanceGuardianResponse? LastStatus { get; private set; }
    internal PerformanceGuiSessionConfiguration? AppliedConfiguration { get; private set; }
    internal string? GuardianReportPath { get; private set; }
    internal Guid? DrainedGpuSession { get; private set; }
    internal bool HasProcess => _process is not null;
    internal bool HasFailedProcess
    {
        get { try { return _process is {HasExited:true,ExitCode:not 0}; } catch(InvalidOperationException) {return false;} }
    }
    internal bool LastStatusFresh
    {
        get
        {
            try { return LastStatus is not null && IsStatusFresh(DateTime.UtcNow.Ticks,Interlocked.Read(ref _lastStatusUtcTicks),_process is { HasExited:false }); }
            catch(InvalidOperationException) { return false; }
        }
    }
    internal static bool IsStatusFresh(long nowTicks,long observedTicks,bool ownerAlive) => ownerAlive&&observedTicks>0&&nowTicks>=observedTicks&&nowTicks-observedTicks<TimeSpan.FromSeconds(6).Ticks;
    // Readiness of the selected domains; an idle, supervised no-limit session is valid too.
    internal bool LimitsActive => LastStatusFresh && LastStatus is { Ok:true,SessionEnabled:true,RuntimeFailure:null } s &&
        (s.CpuEnabled?s.CpuState=="Active":s.CpuState=="Disabled") &&
        (s.GpuEnabled?s.GpuState=="ActiveUnverified":s.GpuState=="Disabled");
    internal bool OwnerRunning {get{try{return _process is{HasExited:false};}catch(InvalidOperationException){return false;}}}
    internal bool SessionAvailable => OwnerSessionConfirmed;
    // Health and identity are different claims. A local failed domain keeps its
    // owner and journal; it does not invalidate the other domain or fan owner.
    // Older replies without scoped evidence retain the conservative health gate.
    internal bool OwnerSessionConfirmed=>LastStatusFresh&&LastStatus is{Ok:true,SessionEnabled:true,PowerSource:"Ac" or "Battery"} s&&
        AppliedConfiguration is not null&&s.Configuration==AppliedConfiguration&&
        (s.DomainIsolationKnown?s.SourceRuntimeActive&&s.SharedRuntimeFailure is null&&
            (s.RuntimeFailure is null||s.CpuRuntimeFailure is not null||s.GpuRuntimeFailure is not null):LimitsActive)&&
        PerformanceRetainedSession.MatchesJournals(s,new(s.CpuSession,s.GpuSession));
    internal bool CanUpdateConfiguration(PerformanceGuiSessionConfiguration next)
    {
        if(!OwnerSessionConfirmed||AppliedConfiguration is not{} before||LastStatus is not{} s)return false;
        var changed=before.ChangedDomains(next);
        return (!changed.Cpu||s.CpuRuntimeFailure is null&&(before.CpuEnabled?s.CpuState=="Active":s.CpuState=="Disabled"))&&
            (!changed.Gpu||s.GpuRuntimeFailure is null&&(before.GpuEnabled?s.GpuState=="ActiveUnverified":s.GpuState=="Disabled"));
    }

    internal PerformanceGuardianClient(string modulesDirectory, Func<ProcessStartInfo, Process?>? startProcess = null,
        Func<PerformanceRecoveryPreview>? recoveryPreview = null)
    {
        _modulePath = Path.Combine(modulesDirectory, "IntelMSR.bin");
        _startProcess = startProcess ?? Process.Start;
        _recoveryPreview = recoveryPreview ?? (()=>PerformanceRecoveryPreview.Read(PerformanceRecoveryPreview.DirectoryPath));
    }

    internal async Task<PerformanceGuardianResponse> EnableAsync(PerformanceGuiSessionConfiguration configuration, Action? ensureCurrent = null)
    {
        configuration.Validate();
        await _gate.WaitAsync().ConfigureAwait(false);
        try
        {
            ensureCurrent?.Invoke();
            if (_process is not null || DrainedGpuSession is not null) throw new InvalidOperationException("Libera y recupera la sesión anterior antes de aplicar otra configuración.");
            var recovery=_recoveryPreview();
            if(recovery.Pending)throw new InvalidOperationException(recovery.Detail);
            var executable = ResolveExecutable();
            using var owner = Process.GetCurrentProcess();
            _ownerPid = owner.Id; _ownerStart = owner.StartTime.ToUniversalTime().Ticks;
            _nonce = Guid.NewGuid(); _pipeName = "VFC.Performance.Gui." + _nonce.ToString("N");
            _startupFailure = null;
            var directory = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "VictusFanControl", "Performance", "gui", _nonce.ToString("N"));
            Directory.CreateDirectory(directory);
            var configPath = Path.Combine(directory, "configuration.json");
            GuardianReportPath = Path.Combine(directory, "guardian-report.json");
            File.WriteAllText(configPath, JsonSerializer.Serialize(configuration));
            var start = new ProcessStartInfo(executable) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true, RedirectStandardOutput = true };
            foreach (var arg in new[] { "--gui-session", "--configuration", configPath, "--module", _modulePath, "--pipe", _pipeName,
                "--nonce", _nonce.ToString("D"), "--owner-pid", _ownerPid.ToString(), "--owner-start", _ownerStart.ToString(), "--report", GuardianReportPath })
                start.ArgumentList.Add(arg);
            _process = _startProcess(start) ?? throw new IOException("No se pudo iniciar Performance Guardian.");
            _guardianStart = _process.StartTime.ToUniversalTime().Ticks;
            _process.ErrorDataReceived += (_, e) => { if (e.Data is not null) { if(e.Data.StartsWith("Performance Guardian failed:",StringComparison.Ordinal))Volatile.Write(ref _startupFailure,e.Data); AppLog.Write("Performance Guardian: " + e.Data); } };
            _process.OutputDataReceived += (_, e) => { if (e.Data is not null) AppLog.Write("Performance Guardian: " + e.Data); };
            _process.BeginErrorReadLine(); _process.BeginOutputReadLine();
            if(_process.HasExited)throw StoppedException();
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(20));
            await ConnectAsync(timeout.Token).ConfigureAwait(false);
            LastStatus = await SendAsync(PerformanceGuardianProtocol.EnableSession, configuration, timeout.Token, beforeWrite:ensureCurrent).ConfigureAwait(false);
            if (!LastStatus.Ok) throw new InvalidOperationException(LastStatus.Code + ": " + LastStatus.Message);
            AppliedConfiguration = configuration;
            return LastStatus;
        }
        catch
        {
            _pipe?.Dispose(); _pipe = null;
            // Retain live or failed owners; a nonzero exit is not proof of restored hardware.
            if (_process is { HasExited: true, ExitCode: 0 }) { _process.Dispose(); _process = null; }
            throw;
        }
        finally { _gate.Release(); }
    }

    internal async Task<PerformanceGuardianResponse> UpdateAsync(PerformanceGuiSessionConfiguration configuration,
        Func<CancellationToken,Task>? beforeSend = null, Action? ensureCurrent = null)
    {
        configuration.Validate();
        using var admission = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        await _gate.WaitAsync(admission.Token).ConfigureAwait(false);
        try
        {
            ensureCurrent?.Invoke();
            if (_process is null || _process.HasExited || !CanUpdateConfiguration(configuration) || AppliedConfiguration is null)
                throw new InvalidOperationException("Actualizar requiere la misma sesión sana y una selección CPU/GPU confirmada.");
            // A pending STATUS owns the transport only, not a performance update.
            // Pause fan dispatch and start the write deadline once this owner is free.
            if(beforeSend is not null)await beforeSend(admission.Token).ConfigureAwait(false);
            admission.Token.ThrowIfCancellationRequested();
            if(AppliedConfiguration==configuration&&LastStatus is {} unchanged)return unchanged;
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(4));
            if (_pipe is null || !_pipe.IsConnected) await ConnectAsync(timeout.Token).ConfigureAwait(false);
            var previous=AppliedConfiguration;
            LastStatus = await SendAsync(PerformanceGuardianProtocol.UpdateConfiguration, configuration, timeout.Token, beforeWrite:() =>
            {
                ensureCurrent?.Invoke();
                LastStatus = null;
            }).ConfigureAwait(false);
            CaptureConfiguration(LastStatus);
            if (!LastStatus.Ok || AppliedConfiguration != configuration || !SessionAvailable ||
                !ProductPerformanceUpdate.RequestedDomainsReady(previous,configuration,LastStatus))
                throw new InvalidOperationException(LastStatus.Code + ": " + LastStatus.Message);
            return LastStatus;
        }
        catch
        {
            // A lost reply is not proof of rollback. Reconnect STATUS to recover committed presets.
            if (LastStatus is null) { _pipe?.Dispose(); _pipe = null; }
            throw;
        }
        finally { _gate.Release(); }
    }

    private void CaptureConfiguration(PerformanceGuardianResponse response)
    {
        if (response.Configuration is not { } configuration) return;
        try
        {
            configuration.Validate();
            if(configuration.CpuEnabled!=response.CpuEnabled||configuration.GpuEnabled!=response.GpuEnabled)
                throw new IOException("Guardian configuration differs from its committed domain selection.");
        }
        catch { LastStatus = null; throw; }
        AppliedConfiguration = configuration;
    }

    internal async Task ReleaseDomainsAsync(bool cpu,bool gpu)
    {
        if(!cpu&&!gpu)return;
        using var deadline=new CancellationTokenSource(TimeSpan.FromSeconds(10));
        await _gate.WaitAsync(deadline.Token).ConfigureAwait(false);
        try
        {
            if(!OwnerRunning||AppliedConfiguration is null)throw new IOException("No hay un propietario CPU/GPU disponible para liberar.");
            if(_pipe is null||!_pipe.IsConnected)await ConnectAsync(deadline.Token).ConfigureAwait(false);
            var previous=AppliedConfiguration;
            LastStatus=null;
            LastStatus=await SendAsync(PerformanceGuardianProtocol.ReleaseDomains,null,deadline.Token,cpu,gpu).ConfigureAwait(false);
            CaptureConfiguration(LastStatus);
            var expected=previous with{CpuEnabled=cpu?false:previous.CpuEnabled,GpuEnabled=gpu?false:previous.GpuEnabled};
            if(!LastStatus.Ok||AppliedConfiguration!=expected||cpu&&LastStatus.CpuState!="Disabled"||gpu&&LastStatus.GpuState!="Disabled")
                throw new IOException(LastStatus.Message);
        }
        catch{if(LastStatus is null){_pipe?.Dispose();_pipe=null;}throw;}
        finally{_gate.Release();}
    }

    internal async Task<PerformanceGuardianResponse?> StatusAsync(CancellationToken cancellationToken=default)
    {
        await _gate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            if (_process is null) return null;
            if (_process.HasExited) throw StoppedException();
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
            timeout.CancelAfter(TimeSpan.FromSeconds(5));
            if (_pipe is null || !_pipe.IsConnected) await ConnectAsync(timeout.Token).ConfigureAwait(false);
            LastStatus = await SendAsync(PerformanceGuardianProtocol.Status, null, timeout.Token).ConfigureAwait(false);
            CaptureConfiguration(LastStatus);
            return LastStatus;
        }
        catch { LastStatus = null; _pipe?.Dispose(); _pipe = null; throw; }
        finally { _gate.Release(); }
    }

    internal async Task<PerformanceRetainedSession> VerifyRetainedSessionAsync(Func<PerformanceRetainedJournals> readJournals)
    {
        // The caller has drained its command queue. The remaining background
        // STATUS reader cannot change selections or replace this child process.
        if(!HasProcess)
        {
            var absent=readJournals();
            if(absent.Cpu is not null||absent.Gpu is not null)throw new IOException("Hay registros CPU/GPU sin un propietario activo confirmado.");
            return new(0,0,0,0,Guid.Empty,null,null,null);
        }
        var status=await StatusAsync().ConfigureAwait(false);
        if(status is null||!OwnerSessionConfirmed||status.PowerSource is not("Ac" or "Battery")||status.Configuration!=AppliedConfiguration||
            !PerformanceRetainedSession.MatchesJournals(status,readJournals()))
            throw new IOException("La sesión CPU/GPU no acredita los registros exactos que se intentan conservar.");
        if(_process is not{HasExited:false} process||process.StartTime.ToUniversalTime().Ticks!=_guardianStart)
            throw new IOException("El propietario CPU/GPU cambió durante la comprobación.");
        return new(_ownerPid,_ownerStart,process.Id,_guardianStart,_nonce,AppliedConfiguration,status.CpuSession,status.GpuSession);
    }
    internal bool StillOwns(PerformanceRetainedSession receipt)
    {
        if(receipt.GuardianPid==0)return !HasProcess&&receipt==new PerformanceRetainedSession(0,0,0,0,Guid.Empty,null,null,null);
        try
        {
            return receipt.OwnerPid==_ownerPid&&receipt.OwnerStart==_ownerStart&&receipt.Nonce==_nonce&&
                _process is{HasExited:false} process&&process.Id==receipt.GuardianPid&&process.StartTime.ToUniversalTime().Ticks==receipt.GuardianStart&&
                OwnerSessionConfirmed&&LastStatus?.PowerSource is "Ac" or "Battery"&&AppliedConfiguration==receipt.Configuration&&
                LastStatus?.CpuSession==receipt.Cpu&&LastStatus?.GpuSession==receipt.Gpu;
        }
        catch(InvalidOperationException){return false;}
    }

    internal async Task CloseAsync()
    {
        await _gate.WaitAsync().ConfigureAwait(false);
        var shutdownRequested=false;
        try
        {
            if (_process is null) return;
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(15));
            if (!_process.HasExited)
            {
                if (_pipe is null || !_pipe.IsConnected) await ConnectAsync(timeout.Token).ConfigureAwait(false);
                shutdownRequested=true;
                LastStatus = await SendAsync(PerformanceGuardianProtocol.Shutdown, null, timeout.Token).ConfigureAwait(false);
                if (IsRecoveryDrainReply(LastStatus))
                {
                    // A failed release is never called Stopped. The private,
                    // authenticated response alone is insufficient: wait for
                    // the native owner to exit before handing off any journal.
                    await _process.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
                    if (_process.ExitCode != PerformanceGuardianProtocol.ExitRecoveryPending)
                        throw new IOException("Guardian no confirmó su salida para recuperación; conserva los journals.");
                    DrainedGpuSession = LastStatus.RecoveryGpuSession;
                    _process.Dispose(); _process = null; _pipe?.Dispose(); _pipe = null;
                    AppliedConfiguration = null; LastStatus = null;
                    throw new IOException("Guardian terminó sin confirmar Reset GPU. La sesión requiere recuperación exclusiva y conserva su journal.");
                }
                if (!LastStatus.Ok || LastStatus.SessionEnabled || LastStatus.Phase != "Stopped")
                    throw new IOException("Guardian no confirmó la liberación: " + LastStatus.Message);
                await _process.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
            }
            if (_process.ExitCode != 0) throw new IOException("Guardian terminó con error " + _process.ExitCode + "; revisa los journals.");
            _process.Dispose(); _process = null; _pipe?.Dispose(); _pipe = null; AppliedConfiguration = null; LastStatus = null;
        }
        catch(Exception)
        {
            // Lost ACK: require a durable receipt bound to this precise child,
            // nonce, parent and target, AND its actual exit. Bare exit 23 or
            // absent journals never authorize recovery or claim GPU release.
            if(shutdownRequested && _process is {HasExited:false} pending)
            {
                using var retirement=new CancellationTokenSource(TimeSpan.FromSeconds(5));
                try { await pending.WaitForExitAsync(retirement.Token).ConfigureAwait(false); }
                catch(OperationCanceledException) { /* Retain live owner; never kill a native mutator. */ }
            }
            if(_process is { HasExited:true,ExitCode:PerformanceGuardianProtocol.ExitRecoveryPending } child &&
                ReadRecoveryReceipt(child) is { } receipt)
            {
                DrainedGpuSession=receipt.GpuSession;
                child.Dispose();_process=null;_pipe?.Dispose();_pipe=null;AppliedConfiguration=null;LastStatus=null;
                throw new IOException("Guardian terminó con liberación GPU pendiente; recibo de cierre validado. Conserva el journal para recuperación exclusiva.");
            }
            throw;
        }
        finally { _gate.Release(); }
    }

    private PerformanceRecoveryHandoffReceipt? ReadRecoveryReceipt(Process child)
    {
        try
        {
            if(GuardianReportPath is null)return null;
            using var stream=new FileStream(GuardianReportPath,FileMode.Open,FileAccess.Read,FileShare.Read);
            if(stream.Length>128*1024)return null;
            using var document=JsonDocument.Parse(stream);
            var root=document.RootElement;
            if(root.GetProperty("ExitReason").GetString()!="CLIENT_RECOVERY_DRAINED_JOURNALS_RETAINED" ||
                root.GetProperty("FinalPhase").GetString()=="Stopped" || root.GetProperty("SourceRuntimeActive").GetBoolean())return null;
            var receipt=root.GetProperty("RecoveryHandoff").Deserialize<PerformanceRecoveryHandoffReceipt>();
            return receipt?.Matches(CpuPowerProductDefaults.TargetProfileId,_nonce,_ownerPid,_ownerStart,child.Id,_guardianStart)==true?receipt:null;
        }
        catch(Exception ex) when(ex is IOException or UnauthorizedAccessException or JsonException or KeyNotFoundException or InvalidOperationException or FormatException)
        { AppLog.Write("Recovery handoff receipt unavailable/invalid: "+ex.Message);return null; }
    }

    internal static bool IsRecoveryDrainReply(PerformanceGuardianResponse response) =>
        !response.Ok && response.Code == PerformanceGuardianProtocol.ReleaseFailedDraining &&
        response.Phase == "SessionEnabled" && response.SessionEnabled && response.GpuEnabled &&
        (!response.CpuEnabled || response.CpuState == "Disabled") && response.GpuState == "RecoveryRequired" &&
        response.RecoveryGpuSession is { } session && session != Guid.Empty;

    private async Task ConnectAsync(CancellationToken token)
    {
        _pipe?.Dispose();
        _pipe = new NamedPipeClientStream(".", _pipeName!, PipeDirection.InOut, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
        using var waiting = CancellationTokenSource.CreateLinkedTokenSource(token);
        var connection = _pipe.ConnectAsync(waiting.Token);
        var exit = _process!.WaitForExitAsync(waiting.Token);
        try
        {
            await Task.WhenAny(connection, exit).ConfigureAwait(false);
            if (_process.HasExited)
            {
                waiting.Cancel();
                try { await connection.ConfigureAwait(false); } catch(Exception ex) when(ex is OperationCanceledException or IOException) { }
                throw StoppedException();
            }
            await connection.ConfigureAwait(false);
        }
        finally { waiting.Cancel(); }
        var hello = await SendAsync(PerformanceGuardianProtocol.Hello, null, token).ConfigureAwait(false);
        if (!hello.Ok) throw new IOException("Guardian rechazó la identidad: " + hello.Message);
    }

    private IOException StoppedException()
    {
        // Already exited: drain redirected error output before reporting the cause.
        _process!.WaitForExit();
        var recovery=_recoveryPreview();
        if(recovery.Pending)return new IOException(recovery.Detail+" Guardian terminó con error "+_process.ExitCode+".");
        var detail = Volatile.Read(ref _startupFailure);
        return new IOException("Performance Guardian terminó con error " + _process.ExitCode +
            "; conserva los registros pendientes y revisa la recuperación. " + (detail ?? "Revisa el informe de liberación."));
    }

    private async Task<PerformanceGuardianResponse> SendAsync(string type, PerformanceGuiSessionConfiguration? configuration, CancellationToken token,
        bool? releaseCpu=null,bool? releaseGpu=null,Action? beforeWrite=null)
    {
        var request = new PerformanceGuardianRequest(PerformanceGuardianProtocol.Version, Guid.NewGuid(), CpuPowerProductDefaults.TargetProfileId,
            _nonce, type, type == PerformanceGuardianProtocol.Hello ? _ownerPid : null,
            type == PerformanceGuardianProtocol.Hello ? _ownerStart : null,
            type==PerformanceGuardianProtocol.ReleaseDomains?releaseCpu:configuration?.CpuEnabled,
            type==PerformanceGuardianProtocol.ReleaseDomains?releaseGpu:configuration?.GpuEnabled,
            type == PerformanceGuardianProtocol.UpdateConfiguration ? configuration : null);
        beforeWrite?.Invoke();
        await PerformanceGuardianCodec.WriteRequestAsync(_pipe!, request, token).ConfigureAwait(false);
        var response = await PerformanceGuardianCodec.ReadResponseAsync(_pipe!, token).ConfigureAwait(false)
            ?? throw new EndOfStreamException("Guardian cerró la conexión.");
        ValidateResponse(request, response);
        Interlocked.Exchange(ref _lastStatusUtcTicks, DateTime.UtcNow.Ticks);
        return response;
    }

    internal static void ValidateResponse(PerformanceGuardianRequest request, PerformanceGuardianResponse response)
    {
        if (response.ProtocolVersion != PerformanceGuardianProtocol.Version || response.RequestId != request.RequestId ||
            response.TargetProfileId != request.TargetProfileId)
            throw new IOException("Guardian response identity/version mismatch.");
    }

    internal static string ResolveExecutable()
    {
        var published = Path.Combine(AppContext.BaseDirectory, "VictusFanControl.PerformanceGuardian.exe");
        if (File.Exists(published)) return published;
        published = Path.Combine(AppContext.BaseDirectory, "performance-guardian", "VictusFanControl.PerformanceGuardian.exe");
        if (File.Exists(published)) return published;
        var directory = new DirectoryInfo(AppContext.BaseDirectory);
        while (directory is not null)
        {
            if (File.Exists(Path.Combine(directory.FullName, "VictusFanControl.sln")))
            {
                var built = Path.Combine(directory.FullName, "src", "VictusFanControl.PerformanceGuardian", "bin", "Release", "net8.0-windows", "VictusFanControl.PerformanceGuardian.exe");
                if (File.Exists(built)) return built;
            }
            directory = directory.Parent;
        }
        throw new FileNotFoundException("Compila la solución Release para disponer de Performance Guardian.");
    }
}
