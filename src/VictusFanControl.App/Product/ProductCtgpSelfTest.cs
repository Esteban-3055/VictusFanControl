using System.Drawing.Imaging;
using System.Text.Json.Nodes;
using VictusFanControl.Hardware.Hp;
using VictusFanControl.Product;
using VictusFanControl.Runtime;

namespace VictusFanControl.App;

internal static class ProductCtgpSelfTest
{
    internal static async Task RunAsync()
    {
        FanHandoffChecks();
        await WmiFanHeartbeatPublicationSelfTest.RunAsync();
        await WmiFanGuardianTimingSelfTest.RunAsync();
        static void Require(bool value, string detail) { if (!value) throw new InvalidOperationException(detail); }
        static void Reject(Action action) { try { action(); } catch (InvalidOperationException) { return; } throw new Exception("Expected rejection."); }
        var fake = new Fake(); var control = fake.Create();
        control.Apply(false); Require(fake.Writes.Count == 0 && fake.Qualifications == 0, "Disabled cTGP touched hardware.");
        control.Apply(true); control.Observe(); control.Apply(true);
        Require(control.Status.Active && fake.Writes.Count == 1 && fake.Intents == 1, "Activation was repeated or not confirmed.");
        fake.Ac = false; control.Observe();
        Require(!control.Status.Active && !control.NeedsRestore && fake.Writes.Count == 2 && fake.Writes[^1][0] == 0, "AC loss failed to restore.");
        control.Restore(); Require(fake.Writes.Count == 2, "Completed restoration was repeated.");
        fake.Ac = true; control.Apply(true); control.Apply(false);
        Require(fake.Writes.Count == 4 && !control.Status.Active, "Explicit source re-entry/release failed.");
        fake.AdapterWatts=65;Reject(()=>control.Apply(true));
        Require(fake.Writes.Count==4&&fake.AdapterQueries==3&&!control.NeedsRestore,
            "Adapter qualification was cached across a new cTGP acquisition.");

        fake = new() { Ac = false }; control = fake.Create(); control.Apply(true);
        Require(fake.Writes.Count == 0 && fake.Qualifications == 0 && control.Status.State == "AcOnly", "Battery enabled cTGP.");
        fake = new() { RejectQualification = true }; control = fake.Create(); Reject(() => control.Apply(true));
        Require(fake.Writes.Count == 0, "Qualification rejection still dispatched.");
        fake = new() { Policy = [0, 0, 1, 0] }; control = fake.Create(); Reject(() => control.Apply(true));
        Require(fake.Writes.Count == 0, "Unexpected baseline was overwritten.");
        fake = new() { RejectIntent = true }; control = fake.Create(); Reject(() => control.Apply(true));
        Require(fake.Writes.Count == 0 && !control.NeedsRestore, "Durable-intent failure did not prevent dispatch.");
        fake = new(); control = fake.Create(); control.Apply(true); fake.Policy = [0, 1, 1, 0];
        Reject(control.Observe); control.Restore(); Reject(() => control.Apply(true));
        Require(fake.Writes.Count == 2, "Externally lost policy was re-enabled.");
        fake = new(); control = fake.Create(); control.Apply(true); fake.RejectRestore = true;
        try { control.Restore(); throw new Exception("Expected failed restore."); } catch (HpBiosCallException) { }
        Require(control.NeedsRestore, "Failed restoration discarded its recovery obligation.");
        fake = new() { ThrowAfterEnable = true }; control = fake.Create(); Reject(() => control.Apply(true));
        Require(control.NeedsRestore && fake.Policy[0] == 1, "Ambiguous enable lost recovery obligation.");
        control.Restore(); Require(!control.NeedsRestore && fake.Policy[0] == 0, "Ambiguous enable was not restored.");
        fake = new(); control = fake.Create(); control.Apply(true);
        var confirmed = control.Status;
        fake.BusyRead = true;
        var deferred = false;
        try { control.Observe(); } catch (CtgpObservationDeferredException) { deferred = true; }
        Require(deferred && control.Status is { Active: true, Managed: true, Failure: null, WaitingReason: not null } &&
            control.Status.Utc == confirmed.Utc && fake.Writes.Count == 1 && control.NeedsRestore,
            "Unsent observation renewed proof, changed ownership, replayed a setter or became a policy failure.");
        fake.BusyRead = false; control.Observe();
        Require(control.Status is { Active: true, WaitingReason: null, Failure: null } && fake.Writes.Count == 1,
            "Successful observation did not clear waiting state without rewriting policy.");
        fake.BusyRead = true; fake.Ac = false;
        try { control.Observe(); throw new Exception("Expected restoration read admission failure."); }
        catch (WmiNativeSlotBusyException) { }
        Require(control.NeedsRestore, "Busy restoration was treated as a retryable active observation.");
        fake = new(); Hp8C40CtgpControl.RestoreRecorded(r =>
        {
            Require(r.CommandType != 0x22 || r.Payload[0] == 0, "Recorded recovery enabled cTGP.");
            if (r.CommandType == 0x22) fake.Policy = r.Payload.ToArray();
            return new(0, fake.Policy.ToArray());
        });
        var resume = new ProductAutomaticResumption(); resume.Arm(); resume.ConfirmActivation();
        resume.Observe(new ProductRuntimeState { FanMode = "Firmware", LifecycleBlocked = true, CtgpFaulted = true }, 100);
        Require(!resume.Wanted, "cTGP fault retained unattended reactivation intent.");
        bool policyFault=false;
        try { ProductRuntime.EnsureCtgpConfirmation(null,ref policyFault);throw new Exception("Missing cTGP confirmation admitted control."); }
        catch(InvalidOperationException) { }
        Require(!policyFault,"Missing telemetry was classified as an external policy failure.");
        resume=new();resume.Arm();resume.ConfirmActivation();
        resume.Observe(new ProductRuntimeState {FanMode="Firmware",LifecycleBlocked=true,CtgpFaulted=policyFault},100);
        Require(resume.Wanted,"Expiry cancelled the intent needed after verified owner release.");
        try { ProductRuntime.EnsureCtgpConfirmation(new("RecoveryRequired",false,true,"External policy changed",DateTimeOffset.UtcNow),ref policyFault); }
        catch(InvalidOperationException) { }
        Require(policyFault,"An explicit cTGP policy failure lost its manual-recovery latch.");
        var readUnavailable = new CtgpObservationUnavailableException(new(new()));
        fake = new(); control = fake.Create(); control.Apply(true); control.Fail(readUnavailable);
        policyFault = false;
        try { ProductRuntime.EnsureCtgpConfirmation(control.Status, ref policyFault); }
        catch (InvalidOperationException) { }
        Require(!policyFault && control.Status.AllowsAutomaticRetry && control.NeedsRestore,
            "Expired read admission became a permanent policy fault or discarded its restore obligation.");
        var receipt = new FanWmiReleaseEvidence(true, true, true, false, "fixture-report", "SUPERVISION_FAILURE")
            { SupervisionCtgp = control.Status };
        Require(!ProductRuntime.CaptureCtgpFault(false, control.Status, receipt) &&
            ProductRuntime.CaptureCtgpFault(true, control.Status, receipt),
            "Interruption/release classification made an admission wait permanent or cleared an earlier policy fault.");
        control.Fail(new TimeoutException("unclassified timeout"));
        try { ProductRuntime.EnsureCtgpConfirmation(control.Status, ref policyFault); }
        catch (InvalidOperationException) { }
        Require(policyFault && !control.Status.AllowsAutomaticRetry, "An unclassified timeout was automatically retried.");
        Require(ProductRuntime.CaptureCtgpFault(false, null, receipt with { SupervisionCtgp = control.Status }),
            "A final release without a live observation lost a policy failure.");
        Require(ProductRuntime.CtgpPresentationState(true,true,VictusFanControl.Control.Adaptive.AdaptiveFanProductionMode.Firmware,false,"Ac",null)=="Faulted" &&
            ProductRuntime.CtgpPresentationState(true,false,VictusFanControl.Control.Adaptive.AdaptiveFanProductionMode.Firmware,false,"Ac",control.Status)=="RecoveryRequired",
            "cTGP presentation hid a released fault or claimed that pending restoration was completed.");
        var activeStatus=new CtgpStatus("Active",true,true,null,DateTimeOffset.UtcNow);
        Require(activeStatus.ConfirmsSelection(true,DateTimeOffset.UtcNow),"Valid Active acknowledgement was rejected.");
        foreach(var invalid in new[]{activeStatus with{Active=false},activeStatus with{Managed=false},
            activeStatus with{Utc=DateTimeOffset.UtcNow.AddSeconds(-6)},activeStatus with{Utc=DateTimeOffset.UtcNow.AddSeconds(30)}})
            Require(!invalid.ConfirmsSelection(true,DateTimeOffset.UtcNow),"Malformed or stale Active acknowledgement was accepted.");
        Require(!new CtgpStatus("RecoveryRequired",false,false,null,DateTimeOffset.UtcNow).ConfirmsSelection(false,DateTimeOffset.UtcNow),
            "Unconfirmed restoration acknowledged the disable request.");

        Require(Hp8C40CtgpRequestScope.Qualified(new(0x20008, 0x22, [1, 1, 1, 0], 4)), "Qualified request rejected.");
        Require(!Hp8C40CtgpRequestScope.Qualified(new(0x20008, 0x22, [80, 1, 1, 0], 4)), "Numeric watts escaped whitelist.");
        Require(!Hp8C40CtgpRequestScope.Qualified(new(0x20008, 0x22, [1, 1, 1, 87], 4)), "Thermal byte modification admitted.");
        Require(!Hp8C40CtgpRequestScope.Qualified(new(0x20008, 0x2E, [50, 50, 0, 0], 0)), "cTGP scope authorized fans.");
        Require(!Hp8C40CtgpRequestScope.Admit(new(0x20008, 0x22, [1, 1, 1, 0], 4)), "Unscoped policy write admitted.");
        using (var scope = new Hp8C40CtgpRequestScope(() => throw new InvalidOperationException("fixture expired owner/AC")))
        {
            Reject(() => Hp8C40CtgpRequestScope.Admit(new(0x20008, 0x22, [1, 1, 1, 0], 4)));
            Require(Hp8C40CtgpRequestScope.Admit(new(0x20008, 0x22, [0, 1, 1, 0], 4)), "Admission closure blocked restoration.");
        }
        var defaults = new ProductProfiles(); Require(!defaults.CtgpEnabled, "cTGP default is not opt-in.");
        Require(ProductProfilesStore.Copy(defaults with { CtgpEnabled = true }).CtgpEnabled, "cTGP preference did not roundtrip.");
        var legacy = JsonNode.Parse(ProductProfilesStore.Serialize(defaults))!.AsObject(); legacy.Remove("ctgpEnabled");
        Require(!ProductProfilesStore.Parse(legacy.ToJsonString()).CtgpEnabled, "Legacy profile enabled cTGP.");
        Directory.CreateDirectory("logs/ctgp-self-test");
        var publication = Path.GetFullPath("logs/ctgp-self-test/publication.json");
        var published = new CtgpReply(Guid.NewGuid(), CtgpStatus.Disabled);
        WmiFanExperiment.WriteJson(publication, published);
        using (var held = new FileStream(publication, FileMode.Open, FileAccess.Read, FileShare.None))
            Require(CtgpPublication.TryRead<CtgpReply>(publication) is null, "Sharing conflict was not deferred.");
        Require(CtgpPublication.TryRead<CtgpReply>(publication)?.Id == published.Id, "Deferred publication was lost.");
        Require(CtgpPublication.TryRead<CtgpReply>(publication + ".missing") is null, "Unpublished response was not deferred.");

        using (var form = new ProductForm("fixture://modules", fixture: new ProductGuiSelfTest.RecordingRuntime(), fixtureProfiles: defaults))
        {
            form.Canvas.Page = ProductPage.Performance; form.Canvas.PerformanceTab = 2;
            form.ClientSize = new(1672, 941); form.PerformLayout();
            form.HandleCommand("ctgp-toggle"); Require(form.Draft.CtgpEnabled, "cTGP toggle did not edit preference.");
            Require(form.Canvas.State.CtgpState == "Disabled", "Preference editing pretended to activate hardware.");
            foreach (var size in new[] { new Size(1672, 941), new Size(1040, 660) })
            {
                form.ClientSize = size; form.PerformLayout();
                using var bitmap = new Bitmap(form.Canvas.Width, form.Canvas.Height);
                form.Canvas.DrawToBitmap(bitmap, new(0, 0, bitmap.Width, bitmap.Height));
                Require(form.Canvas.Hits.Count(h => h.Id.StartsWith("perf-tab-")) == 5, "Five performance tabs missing.");
                Require(form.Canvas.Hits.Any(h => h.Id == "ctgp-toggle" && h.Enabled), "cTGP option inaccessible.");
                Directory.CreateDirectory("logs/ctgp-self-test"); bitmap.Save($"logs/ctgp-self-test/ctgp-{size.Width}.png", ImageFormat.Png);
            }
            form.Canvas.State = form.Canvas.State with { FanMode = "Automatic" };
            form.HandleCommand("ctgp-toggle"); Require(form.Draft.CtgpEnabled, "Toggle changed an active session without Firmware.");
        }

        var folder = Path.GetFullPath(Path.Combine("logs/ctgp-self-test", "guardian-" + Guid.NewGuid().ToString("N")));
        await using var guardian = new WmiFanGuiGuardianClient(fixture: true, fixtureDirectory: folder);
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(20));
        await guardian.StartAsync(timeout.Token).ConfigureAwait(false); await guardian.SetCtgpAsync(true, timeout.Token).ConfigureAwait(false);
        Require(guardian.Ctgp is { Active: true }, "Fixture IPC activation not confirmed.");
        await guardian.SetCtgpAsync(false, timeout.Token).ConfigureAwait(false);
        Require(guardian.Ctgp is { Active: false }, "Fixture IPC restoration not confirmed.");
        var released = await guardian.ReleaseAsync(timeout.Token).ConfigureAwait(false);
        Require(released.GuardianLeaseRetired, "cTGP fixture lease not retired.");
        var statusPath = Path.Combine(folder, "ctgp-status.json");
        var cachedDirectory=Path.Combine(folder,"status-reader");Directory.CreateDirectory(cachedDirectory);
        await using(var statusReader=new WmiFanGuiGuardianClient(fixture:true,fixtureDirectory:cachedDirectory))
        {
            var observationPath=Path.Combine(cachedDirectory,"ctgp-status.json");
            var fresh=new CtgpStatus("Active",true,true,null,DateTimeOffset.UtcNow);
            WmiFanExperiment.WriteJson(observationPath,fresh);
            Require(statusReader.Ctgp is {Active:true},"Initial current observation missing.");
            WmiFanExperiment.WriteJson(observationPath,fresh with{Utc=fresh.Utc.AddSeconds(-30)});
            Require(statusReader.Ctgp?.Utc==fresh.Utc,"An older file replaced the confirmed current observation.");
            WmiFanExperiment.WriteJson(observationPath,fresh with{Utc=fresh.Utc.AddSeconds(-30),Failure="older failure"});
            Require(statusReader.Ctgp is {Active:true,Failure:null},"An older failure replaced a newer live confirmation.");
            File.WriteAllText(observationPath,"{");
            Require(statusReader.Ctgp?.Utc==fresh.Utc,"A malformed replacement discarded the recent observation.");
            await Task.Delay(CtgpStatus.ConfirmationLifetime+TimeSpan.FromMilliseconds(50));
            Require(statusReader.Ctgp is null,"Retrying a malformed publication renewed an expired observation.");
        }
        WmiFanExperiment.WriteJson(statusPath, new CtgpStatus("Active", true, true, null, DateTimeOffset.UtcNow.AddMinutes(-1)));
        Require(guardian.Ctgp is null, "Expired cTGP observation was accepted.");
        using (var held = new FileStream(statusPath, FileMode.Open, FileAccess.Read, FileShare.None))
            Require(guardian.Ctgp is null, "Sharing retry refreshed an expired observation.");
        Console.WriteLine("PASS: cTGP opt-in, fixed whitelist, AC-only lifecycle, external-policy rejection, failed restore retention, profile roundtrip, background UI renders and detached guardian fixture IPC. No hardware writes.");
    }

    internal static void FanHandoffChecks()
    {
        static void Check(bool ok) { if (!ok) throw new InvalidOperationException("cTGP handoff regression"); }
        var fake = new Fake();
        var control = fake.Create();
        control.Apply(true);
        control.ObserveAfterFanRelease();
        Check(control.Status.Active && control.NeedsRestore && fake.Writes.Count == 1);
        fake.Policy = [0,1,1,0];
        control.ObserveAfterFanRelease();
        Check(control.Status is { State:"Waiting", Active:false, Managed:false, Failure:null } &&
            control.Status.FanReleasePolicyTrace?.Contains("post=00010100; confirm=00010100")==true);
        control.Observe();
        Check(fake.Writes.Count == 1 && !control.NeedsRestore);
        control.Apply(true);
        Check(control.Status.Active && fake.AdapterQueries == 2 && fake.Intents == 2 && fake.Writes.Count == 2);
        fake.Policy = [0,0,1,0];
        try { control.ObserveAfterFanRelease(); throw new Exception("Unknown policy admitted"); }
        catch (CtgpExternalPolicyChangedException error) { control.Fail(error); }
        Check(control.Status.RequiresManualRecovery && control.Status.Failure!.Contains("00000100"));
        fake = new Fake();
        control = fake.Create(); control.Apply(true); fake.Policy = [0,1,1,0];
        try { control.Observe(); throw new Exception("Unrelated reset admitted"); }
        catch (CtgpExternalPolicyChangedException error) { control.Fail(error); }
        Check(control.Status.RequiresManualRecovery);
    }

    private sealed class Fake
    {
        internal bool Ac = true, RejectQualification, RejectIntent, RejectRestore, ThrowAfterEnable, BusyRead;
        internal byte[] Policy = [0, 1, 1, 0];
        internal int Qualifications, Intents;
        internal int AdapterWatts=200,AdapterQueries;
        internal List<byte[]> Writes = [];
        internal Hp8C40CtgpControl Create() => new(r =>
        {
            if (r.CommandType == 0x21 && BusyRead) throw new WmiNativeSlotBusyException();
            if (r.CommandType == 0x28) { AdapterQueries++;var data = new byte[128]; data[0] = (byte)(AdapterWatts&255);data[1]=(byte)(AdapterWatts>>8);return new(0, data); }
            if (r.CommandType == 0x22)
            {
                Writes.Add(r.Payload.ToArray());
                if (RejectRestore && r.Payload[0] == 0) return new(5, new byte[4]);
                Policy = r.Payload.ToArray();
                if (ThrowAfterEnable && r.Payload[0] == 1) throw new InvalidOperationException("Fixture ambiguous native return.");
            }
            return new(0, Policy.ToArray());
        }, () => Ac, () => { Qualifications++; if (RejectQualification) throw new InvalidOperationException("fixture qualification"); },
            () => { if (RejectIntent) throw new InvalidOperationException("fixture intent"); Intents++; });
    }
}
