using System.Management;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using VictusFanControl.Hardware.Windows;
using VictusFanControl.Runtime;

namespace VictusFanControl.Hardware.Hp;

internal sealed record CtgpCommand(Guid Id, int OwnerPid, long OwnerStartUtcTicks, bool Enabled);
internal sealed record CtgpReply(Guid Id, CtgpStatus Status);
internal sealed class CtgpObservationDeferredException(WmiNativeSlotBusyException inner)
    : TimeoutException("cTGP: lectura pendiente de acceso WMI; no se envió la consulta.", inner);
internal sealed class CtgpObservationUnavailableException(CtgpObservationDeferredException inner)
    : TimeoutException("cTGP: venció la confirmación mientras esperaba acceso WMI.", inner);
internal sealed class CtgpActivationDeferredException(string reason) : IOException(reason);
// Raised only before a cTGP policy setter or ownership acquisition. Read-only
// adapter/baseline checks may have completed; they acquire no policy to restore.
internal sealed class CtgpQualificationRejectedException(string reason,Exception? inner=null) : InvalidOperationException(reason,inner);
internal sealed class CtgpObservationReadException(Exception inner)
    : IOException("cTGP: falló la consulta de política HP ("+inner.GetType().Name+", 0x"+unchecked((uint)inner.HResult).ToString("X8")+"). "+inner.Message,inner);
internal sealed class CtgpExternalPolicyChangedException(string observed = "desconocida")
    : InvalidOperationException($"cTGP difiere de 01010100 (lectura {observed}). Origen sin confirmar. Se libera sin reactivarlo.");
internal sealed record CtgpFailureDiagnostic(string ExceptionType,int HResult,string Operation,string Detail,string? InnerType);
internal static class CtgpPublication
{
    internal static T? TryRead<T>(string path) where T : class
    {
        // Keep the complete old publication readable while ReplaceFile installs the next one.
        try
        {
            using var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
            return JsonSerializer.Deserialize<T>(file) ?? throw new JsonException("Publicación cTGP vacía.");
        }
        catch (FileNotFoundException) { return null; }
        catch (IOException ex) when (WmiFanHeartbeatMonitor.IsSharingViolation(ex)) { return null; }
    }
}
internal sealed record CtgpStatus(string State, bool Active, bool Managed, string? Failure, DateTimeOffset Utc)
{
    public string? FanReleasePolicyTrace { get; init; }
    public string? WaitingReason { get; init; }
    public string? FailureKind { get; init; }
    public CtgpFailureDiagnostic? Diagnostic {get;init;}
    internal bool AllowsAutomaticRetry => State == "RecoveryRequired" && !Active && Managed && Failure is not null &&
        FailureKind is "ObservationAdmissionTimeout" or "ObservationReadFailure";
    internal bool RequiresManualRecovery => Failure is not null && !AllowsAutomaticRetry;
    internal static readonly TimeSpan ConfirmationLifetime = TimeSpan.FromSeconds(5);
    internal bool FreshAt(DateTimeOffset now) => now >= Utc && now - Utc <= ConfirmationLifetime;
    internal bool ConfirmsSelection(bool enabled, DateTimeOffset now) => Failure is null && FreshAt(now) &&
        (enabled ? State == "Active" && Active && Managed || State == "AcOnly" && !Active && !Managed :
            (State is "Disabled" or "Restored" or "AcOnly") && !Active && !Managed);
    internal static CtgpStatus Disabled => new("Disabled", false, false, null, DateTimeOffset.UtcNow);
}

/// <summary>Fixed, qualified 8C40 policy only. Never a watts or arbitrary WMI interface.</summary>
internal sealed class Hp8C40CtgpControl
{
    private readonly Func<HpBiosRequest, HpBiosResponse> _send;
    private readonly Func<bool> _ac;
    private readonly Action _qualify;
    private readonly Action _persistIntent;
    private bool _qualified, _owned, _externallyLost;
    internal CtgpStatus Status { get; private set; } = CtgpStatus.Disabled;
    internal bool NeedsRestore => _owned;
    internal Hp8C40CtgpControl(Func<HpBiosRequest, HpBiosResponse> send, Func<bool> ac,
        Action qualify, Action persistIntent) => (_send, _ac, _qualify, _persistIntent) = (send, ac, qualify, persistIntent);

    internal void Apply(bool enabled)
    {
        if (!enabled || !_ac()) { Restore(); SetStatus(enabled ? "AcOnly" : "Disabled", false); return; }
        if (_externallyLost) throw new InvalidOperationException("cTGP cambió fuera de esta sesión; no se vuelve a activar.");
        if (_owned) { Observe(); return; }
        if (!_qualified)
        {
            try { _qualify(); }
            catch(Exception error) when(error is not WmiNativeSlotBusyException) { throw new CtgpQualificationRejectedException(error.Message,error); }
            _qualified = true;
        }
        var adapter = Send(0x28, [0, 0, 0, 0], 128);
        if (adapter.Length < 2 || adapter[0] + 256 * adapter[1] != 200)
            throw new CtgpQualificationRejectedException("cTGP requiere el cargador HP de 200 W validado en cada nueva activación.");
        if (!Read().SequenceEqual(new byte[] { 0, 1, 1, 0 }))
            throw new CtgpQualificationRejectedException("La política HP inicial difiere de la calificada; cTGP no se modifica.");
        _persistIntent(); // Durable before the setter; a failure prevents dispatch.
        _owned = true; // A rejected/throwing native call may still have changed policy.
        if (!_ac()) throw new InvalidOperationException("La fuente cambió antes de activar cTGP.");
        Send(0x22, [1, 1, 1, 0], 4);
        if (!Read().SequenceEqual(new byte[] { 1, 1, 1, 0 }))
            throw new InvalidOperationException("HP no confirmó la activación de cTGP.");
        SetStatus("Active", true);
    }

    internal void Observe() => ObserveCore(false);

    // Called only after BOTH fan release commands were accepted and recorded.
    // Never delay a thermal handoff to collect a pre-release sample.
    internal void ObserveAfterFanRelease() => ObserveCore(true);

    private void ObserveCore(bool afterFanRelease)
    {
        if (!_owned) { Status = Status with { Utc = DateTimeOffset.UtcNow }; return; }
        if (!_ac()) { Restore(); SetStatus("AcOnly", false); return; }
        byte[] policy;
        string? trace = null;
        try
        {
            policy = Read();
            if (afterFanRelease)
            {
                var now = DateTimeOffset.UtcNow;
                trace = $"last={Status.State}@{Status.Utc:O}; post={Convert.ToHexString(policy)}";
                if (Status is { State: "Active", Active: true, Managed: true, Failure: null, WaitingReason: null }
                    && Status.FreshAt(now) && policy.SequenceEqual(new byte[] { 0, 1, 1, 0 }))
                {
                    var confirmation = Read();
                    trace += $"; confirm={Convert.ToHexString(confirmation)}";
                    if (confirmation.SequenceEqual(policy) && _ac() && Status.FreshAt(DateTimeOffset.UtcNow))
                    {
                        // Already at baseline. Reconciliation must recheck intent, AC,
                        // adapter and baseline before any future activation.
                        _owned = false;
                        _qualified = false;
                        Status = new("Waiting", false, false, null, DateTimeOffset.UtcNow)
                        {
                            WaitingReason = "cTGP volvió al valor inicial tras liberar ventiladores. Pendiente de validación.",
                            FanReleasePolicyTrace = trace
                        };
                        return;
                    }
                }
            }
        }
        catch (WmiNativeSlotBusyException ex)
        {
            // A skipped read is not evidence of a policy change. Keep the
            // ORIGINAL confirmation date; the GUI's freshness fence still applies.
            Status = Status with { WaitingReason = ex.Message };
            throw new CtgpObservationDeferredException(ex);
        }
        catch(Exception error){throw new CtgpObservationReadException(error);}
        if (!policy.SequenceEqual(new byte[] { 1, 1, 1, 0 }))
        {
            _externallyLost = true;
            throw new CtgpExternalPolicyChangedException(trace ?? Convert.ToHexString(policy));
        }
        SetStatus("Active", true);
        if (trace is not null) Status = Status with { FanReleasePolicyTrace = trace };
    }

    internal void Restore()
    {
        if (!_owned) return;
        Send(0x22, [0, 1, 1, 0], 4);
        if (!Read().SequenceEqual(new byte[] { 0, 1, 1, 0 }) ||
            !Read().SequenceEqual(new byte[] { 0, 1, 1, 0 }))
            throw new InvalidOperationException("Restauración cTGP sin confirmar; conservar la sesión pendiente.");
        _owned = false;
        SetStatus("Restored", false);
    }

    internal void Fail(Exception error,string operation="Unknown")
    {
        var original=error is CtgpObservationReadException&&error.InnerException is{} inner?inner:error;
        var message=string.IsNullOrWhiteSpace(error.Message)?original.GetType().Name+" (0x"+unchecked((uint)original.HResult).ToString("X8")+")":error.Message;
        var detail=error.ToString();if(detail.Length>12000)detail=detail[..12000];
        Status=new("RecoveryRequired",false,_owned,message,DateTimeOffset.UtcNow)
        {FailureKind=error switch{CtgpQualificationRejectedException=>"QualificationRefused",CtgpObservationUnavailableException=>"ObservationAdmissionTimeout",CtgpObservationReadException=>"ObservationReadFailure",CtgpExternalPolicyChangedException=>"ExternalPolicyChanged",_=>null},
            Diagnostic=new(original.GetType().FullName??original.GetType().Name,original.HResult,operation,detail,original.InnerException?.GetType().FullName)};
    }
    internal void DeferActivation(WmiNativeSlotBusyException error)
    {
        if(_owned)throw new InvalidOperationException("Una política adquirida no puede pasar a espera de activación.");
        Status=new("Waiting",false,false,null,DateTimeOffset.UtcNow){WaitingReason=error.Message};
    }
    internal static void RestoreRecorded(Func<HpBiosRequest, HpBiosResponse> send)
    {
        var recovery = new Hp8C40CtgpControl(send, () => true, () => { }, () => { }) { _owned = true };
        recovery.Restore();
    }
    private void SetStatus(string state, bool active) => Status = new(state, active, _owned, null, DateTimeOffset.UtcNow);
    private byte[] Read() => Send(0x21, [0, 0, 0, 0], 4);
    private byte[] Send(uint type, byte[] data, int output)
    {
        var reply = _send(new(0x20008, type, data, output));
        if (reply.ReturnCode != 0 || reply.Data.Length < output)
            throw new HpBiosCallException($"HP cTGP: respuesta inválida (tipo {type:X}, rc={reply.ReturnCode}).");
        return reply.Data;
    }
}

/// <summary>Synchronous guardian-only capability. It cannot authorize fan or arbitrary HP requests.</summary>
internal sealed class Hp8C40CtgpRequestScope : IDisposable
{
    [ThreadStatic] private static Hp8C40CtgpRequestScope? _current;
    private readonly Hp8C40CtgpRequestScope? _previous;
    private readonly Action _admitEnable;
    internal Hp8C40CtgpRequestScope(Action admitEnable) { _previous = _current; _current = this; _admitEnable = admitEnable; }
    internal static bool Qualified(HpBiosRequest r) => r.Command == 0x20008 && r.Payload.Length == 4 &&
        ((r.CommandType == 0x21 && r.OutputSize == 4 || r.CommandType == 0x28 && r.OutputSize == 128) && r.Payload.All(b => b == 0) ||
         r.CommandType == 0x22 && r.OutputSize == 4 &&
         (r.Payload.SequenceEqual(new byte[] { 1, 1, 1, 0 }) || r.Payload.SequenceEqual(new byte[] { 0, 1, 1, 0 })));
    internal static bool Admit(HpBiosRequest r)
    {
        if (_current is null || !Qualified(r)) return false;
        if (r.CommandType == 0x22 && r.Payload[0] == 1) _current._admitEnable();
        return true;
    }
    internal static void BeforeNative(HpBiosRequest r)
    {
        if (r.Command == 0x20008 && r.CommandType is 0x21 or 0x22 or 0x28 && !Admit(r))
            throw new InvalidOperationException("cTGP sin autorización del guardián WMI.");
    }
    public void Dispose() => _current = _previous;
}

internal static class Hp8C40CtgpQualification
{
    internal static void Verify()
    {
        if (HpHardwareTargetResolver.Resolve(HardwareIdentityReader.ReadCurrent(), out _) != Hp8C40TargetProfile.Instance)
            throw new InvalidOperationException("cTGP no calificado para este equipo/BIOS.");
        var size = Native.GetSystemFirmwareTable(0x41435049, 0x54445344, null, 0);
        if (size != 678970) throw new InvalidOperationException("DSDT cTGP no calificada.");
        var bytes = new byte[size];
        if (Native.GetSystemFirmwareTable(0x41435049, 0x54445344, bytes, size) != size ||
            Convert.ToHexString(SHA256.HashData(bytes)) != "E4AB0DA54F9E18B50F68D6F38ECA5E7B95DB04FCC9435B8B8E732871FCB8ED39")
            throw new InvalidOperationException("Firmware distinto del auditado para cTGP.");
        using var query = new ManagementObjectSearcher("SELECT PNPDeviceID FROM Win32_VideoController");
        query.Options.Timeout = TimeSpan.FromSeconds(3);
        using var results = query.Get();
        var matched = false;
        foreach (ManagementObject gpu in results)
        { using (gpu) { matched |= gpu["PNPDeviceID"]?.ToString()?.Contains("VEN_10DE&DEV_28A0&SUBSYS_8C40103C", StringComparison.OrdinalIgnoreCase) == true; } }
        if (!matched) throw new InvalidOperationException("GPU/subsystem no calificado para cTGP.");
        if (Native.nvmlInit_v2() != 0) throw new InvalidOperationException("NVML no disponible para calificar cTGP.");
        try
        {
            var driver = new StringBuilder(96); var bios = new StringBuilder(96);
            if(Native.nvmlSystemGetDriverVersion(driver,96)!=0)throw new InvalidOperationException("No se pudo comprobar el controlador NVIDIA para cTGP.");
            if(Native.nvmlDeviceGetHandleByIndex_v2(0,out var device)!=0)throw new InvalidOperationException("No se pudo identificar la GPU para cTGP.");
            if(Native.nvmlDeviceGetVbiosVersion(device,bios,96)!=0)throw new InvalidOperationException("No se pudo comprobar la VBIOS para cTGP.");
            if(Native.nvmlDeviceGetPowerManagementLimitConstraints(device,out _,out var max)!=0)
                throw new InvalidOperationException("No se pudo comprobar el máximo de potencia para cTGP.");
            VerifyNvmlIdentity(driver.ToString(),bios.ToString(),max);
        }
        finally { Native.nvmlShutdown(); }
    }
    internal static void VerifyNvmlIdentity(string driver,string vbios,uint maximumMilliwatts)
    {
        // The user explicitly allows driver updates. Preserve API availability,
        // exact VBIOS and hardware power identity without a driver allowlist.
        if(string.IsNullOrWhiteSpace(driver))throw new InvalidOperationException("No se pudo identificar el controlador NVIDIA para cTGP.");
        if(!vbios.Equals("95.07.2B.00.54",StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException($"cTGP no activado: VBIOS {vbios}; versión calificada 95.07.2B.00.54.");
        if(maximumMilliwatts!=75000)throw new InvalidOperationException($"cTGP no activado: máximo de potencia {maximumMilliwatts} mW; valor calificado 75000 mW.");
    }
    private static class Native
    {
        [DllImport("kernel32.dll")] internal static extern uint GetSystemFirmwareTable(uint provider, uint table, byte[]? data, uint size);
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlInit_v2();
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlShutdown();
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlSystemGetDriverVersion(StringBuilder value, uint length);
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlDeviceGetHandleByIndex_v2(uint index, out IntPtr device);
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlDeviceGetVbiosVersion(IntPtr device, StringBuilder value, uint length);
        [DllImport("nvml.dll", CallingConvention = CallingConvention.Cdecl)] internal static extern int nvmlDeviceGetPowerManagementLimitConstraints(IntPtr device, out uint min, out uint max);
    }
}
