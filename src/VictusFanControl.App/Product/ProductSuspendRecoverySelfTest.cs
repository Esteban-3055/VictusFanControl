using System.Diagnostics;
using System.Reflection;
using System.Text.Json;
using VictusFanControl.Control;
using VictusFanControl.Hardware.Hp;
using VictusFanControl.Runtime;

namespace VictusFanControl.App;

internal static partial class WmiSharedGuardianSelfTest
{
    internal static async Task<int> RunSuspendRecoveryAsync()
    {
        try
        {
            await LifecycleTaskSettlementAsync();
            DriverUpdateQualification();
            await RefusedCtgpFanReceiptAsync();
            await RefusedCtgpFanReceiptAsync(concurrentRead:true);
            foreach(var scenario in new[]{"valid","foreign-command","native-uncertain"})await ClosedScopedReceiptAsync(scenario);
            await WaitForNativeCompletionAsync();
            await ProductRuntimePerformanceSelfTest.RunSuspendRuntimeChecksAsync();
            await ProductRuntimePerformanceSelfTest.RunQualificationRuntimeChecksAsync();
            Console.WriteLine("PASS suspension recovery: refused unowned cTGP, exact scoped/final evidence, pending native drain, coalesced late confirmation, fresh resume, no desktop or hardware control.");
            return 0;
        }
        catch(Exception error){Console.Error.WriteLine(error);return 1;}
    }
    private static void DriverUpdateQualification()
    {
        foreach(var version in new[]{"621.01","621.40","621.47","999.99"})
            Hp8C40CtgpQualification.VerifyNvmlIdentity(version,"95.07.2B.00.54",75000);
        foreach(var identity in new[]{("","95.07.2B.00.54",75000u),("621.47","OTHER",75000u),("621.47","95.07.2B.00.54",120000u)})
        {
            var rejected=false;try{Hp8C40CtgpQualification.VerifyNvmlIdentity(identity.Item1,identity.Item2,identity.Item3);}catch(InvalidOperationException){rejected=true;}
            Require(rejected,"Removing the driver allowlist weakened VBIOS, power identity or API availability checks.");
        }
        Console.WriteLine("PASS driver updates: 621.01/621.40/621.47 and future versions accepted; missing identity, different VBIOS and power maximum still refused.");
    }
    private static async Task LifecycleTaskSettlementAsync()
    {
        var recovery=new ProductLifecycleReleaseRecovery();long now=0;recovery.Clock=()=>now;
        int calls=0;var proof=new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var failed=Task.FromException(new IOException("original pending cleanup"));
        Task Confirm(){Interlocked.Increment(ref calls);return proof.Task;}
        var first=recovery.SettleAsync(failed,Confirm);var second=recovery.SettleAsync(failed,Confirm);
        Require(ReferenceEquals(first,second)&&!first.IsCompleted,"Duplicate resume did not coalesce or invented completion.");
        proof.SetResult();await first;await recovery.SettleAsync(failed,Confirm);
        Require(calls==1,"A settled cleanup confirmation was replayed.");
        var unknown=Task.FromException(new IOException("other exact boundary"));
        Task Refuse(){Interlocked.Increment(ref calls);return Task.FromException(new IOException("native completion unknown"));}
        var denied=recovery.SettleAsync(unknown,Refuse);try{await denied;}catch(IOException){}
        Require(denied.IsFaulted&&ReferenceEquals(denied,recovery.SettleAsync(unknown,Refuse)),"Uncertain cleanup resumed or retried without cooldown.");
        now=10000;await recovery.SettleAsync(unknown,()=>Task.CompletedTask);
        Require(calls==2,"Cooldown replayed an unconfirmed operation.");
        var pending=new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var waiting=recovery.SettleAsync(pending.Task,()=>throw new IOException("must not run"));
        Require(!waiting.IsCompleted,"Pending native release was treated as complete.");pending.SetResult();await waiting;
        Console.WriteLine("PASS lifecycle task: exact failure key, one concurrent confirmation, pending wait, uncertainty blocked, bounded retry and settled idempotence.");
    }
    private static async Task RefusedCtgpFanReceiptAsync(bool concurrentRead=false)
    {
        var folder=Path.Combine(Path.GetTempPath(),"Victus-suspend-refused-"+Guid.NewGuid().ToString("N"));Directory.CreateDirectory(folder);
        using var owner=Process.GetCurrentProcess();var raw=new WmiFanGuiGuardianClient(fixture:true,fixtureDirectory:folder);
        typeof(WmiFanGuiGuardianClient).GetField("_child",BindingFlags.NonPublic|BindingFlags.Instance)!.SetValue(raw,Process.GetCurrentProcess());
        using var stop=new CancellationTokenSource();
        var pulse=Task.Run(async()=>{try{while(true){raw.Heartbeat();await Task.Delay(50,stop.Token);}}catch(OperationCanceledException)when(stop.IsCancellationRequested){}});
        var readMarker=Path.Combine(folder,"native-inflight.json");
        var host=WmiFanGuiGuardianHost.RunAsync(["fixture","--session-dir",folder,"--owner-pid",owner.Id.ToString(),"--owner-start",owner.StartTime.ToUniversalTime().Ticks.ToString()],true,
            fixtureCtgpQualification:()=>
            {
                if(concurrentRead)File.WriteAllText(readMarker,"Fixture parent RPM read still running; no cTGP request dispatched");
                throw new InvalidOperationException("Fixture unowned compatibility refusal");
            });
        try
        {
            using var budget=new CancellationTokenSource(TimeSpan.FromSeconds(12));
            while(!File.Exists(Path.Combine(folder,"ready.json")))await Task.Delay(20,budget.Token);
            raw.BeginFanSession();raw.PersistIntent(30);
            try{await raw.SetCtgpAsync(true,budget.Token);throw new InvalidOperationException("Qualification fixture did not refuse.");}catch(CtgpQualificationRejectedException){}
            Require(!host.IsCompleted&&!File.Exists(Path.Combine(folder,"stop.signal")),"An unowned qualification refusal stopped the shared guardian during an unrelated RPM read.");
            if(concurrentRead)File.Delete(readMarker);
            var receipt=await raw.ReleaseFanDomainAsync(budget.Token);
            Require(receipt is{FanDomainReleased:true,ReleaseRequestAccepted:true,LegacyDefaultRequestAccepted:true}&&raw.Ctgp is{Managed:false,Active:false,Failure:not null}&&!host.IsCompleted,
                "An unowned cTGP refusal invalidated confirmed fan cleanup or erased the fault.");
            var reply=CtgpPublication.TryRead<WmiFanDomainReply>(Path.Combine(folder,"fan-domain-reply.json"))!;
            Require(!raw.FanReplyMatches(reply with{OwnerPid=owner.Id+1},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{FanSession=Guid.NewGuid()},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Utc=DateTimeOffset.UtcNow.AddSeconds(10)},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Utc=DateTimeOffset.UtcNow.AddSeconds(-6)},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Ctgp=reply.Ctgp! with{Managed=true}},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{ReleaseRequestAccepted=false},reply.Id,owner,folder,true,true),"Fan receipt admitted foreign, stale, owned or incomplete evidence.");
            var fanOnly = reply with { Ctgp = null };
            Require(!raw.FanReplyMatches(fanOnly,reply.Id,owner,folder,true,true)&&
                raw.FanReplyMatches(fanOnly,reply.Id,owner,folder,true,false)&&
                !raw.FanReplyMatches(fanOnly with { FanSession = Guid.NewGuid() },reply.Id,owner,folder,true,false),
                "Standalone fan evidence must require exact identity and must not admit a live handoff.");
            var marker=Path.Combine(folder,"native-inflight.json");File.WriteAllText(marker,"fixture uncertainty");
            try{Require(!raw.FanReplyMatches(reply,reply.Id,owner,folder,true,true),"Pending native work was ignored.");}finally{File.Delete(marker);}
        }
        finally{if(concurrentRead)File.Delete(readMarker);WmiFanGuiGuardianHost.RequestStop(folder,"FIXTURE_COMPLETE");await host.WaitAsync(TimeSpan.FromSeconds(10));stop.Cancel();await pulse;await raw.DisposeAsync();}
        using var report=JsonDocument.Parse(File.ReadAllText(Path.Combine(folder,"guardian-report.json")));
        var requests=report.RootElement.GetProperty("FixtureRequests").EnumerateArray().Select(r=>r.GetProperty("CommandType").GetInt32()).ToArray();
        Require(requests.Count(t=>t==0x2E)==1&&requests.Count(t=>t==0x1A)==1&&!requests.Contains(0x22),"Refused cTGP acquired policy or repeated fan cleanup.");
        Console.WriteLine("PASS rejected unowned cTGP keeps fault while exact fan release succeeds; foreign/stale/owned/pending receipts blocked; exactly one release/default.");
    }
    private static async Task ClosedScopedReceiptAsync(string scenario)
    {
        var raw=new WmiFanGuiGuardianClient(fixture:true);var sends=0;
        var backend=new Hp8C40WmiFanControlBackend(raw,_=>{sends++;return 0;},sharedGuardian:true);
        string? marker=null;
        try
        {
            await backend.EnterCustomModeAsync(default);await backend.ApplyAsync(new FanCommand(30,30,"fixture closure"),default);
            var directory=raw.SessionDirectory;
            await raw.ReleaseFanDomainAsync(default); // backend has not yet consumed this accepted proof.
            using var ready=JsonDocument.Parse(File.ReadAllText(Path.Combine(directory,"ready.json")));
            using var child=Process.GetProcessById(ready.RootElement.GetProperty("GuardianPid").GetInt32());
            WmiFanGuiGuardianHost.RequestStop(directory,"FIXTURE_CLOSED_AFTER_SCOPED");await child.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(15));
            if(scenario=="foreign-command")
            {
                var path=Path.Combine(directory,"fan-domain-command.json");var command=CtgpPublication.TryRead<WmiFanDomainCommand>(path)!;
                WmiFanExperiment.WriteJson(path,command with{Id=Guid.NewGuid()});
            }
            if(scenario=="native-uncertain"){marker=Path.Combine(directory,"native-uncertain.signal");File.WriteAllText(marker,"fixture");}
            var before=sends;bool refused=false;try{await backend.RestoreFirmwareAutoAsync(default);}catch(Exception e)when(e is IOException or InvalidOperationException){refused=true;}
            Require(refused==(scenario!="valid")&&sends==before,"Closed scoped receipt bypassed identity/uncertainty or replayed a setter.");
            if(!refused)Require(backend.ReleaseEvidence is{GuardianLeaseRetired:true,ReleaseRequestAccepted:true,LegacyDefaultRequestAccepted:true},"Exact scoped proof was lost after child exit.");
        }
        finally
        {
            if(marker is not null)File.Delete(marker);
            try{await backend.DisposeAsync();}catch(Exception)when(scenario!="valid"){}
            await raw.DisposeAsync();
        }
        Console.WriteLine("PASS closed scoped proof "+scenario+": bound receipt composition, zero native replay.");
    }
    private static async Task WaitForNativeCompletionAsync()
    {
        var raw=new WmiFanGuiGuardianClient(fixture:true);using var entered=new ManualResetEventSlim();using var drain=new ManualResetEventSlim();Task? held=null;
        try
        {
            await raw.StartAsync(default);var directory=raw.SessionDirectory;
            held=Task.Run(()=>{using var mutex=new Mutex(false,WmiFanExperimentBoundary.FixtureNativeMutexName(directory));mutex.WaitOne();try{entered.Set();if(!drain.Wait(10000))throw new IOException("fixture drain timeout");}finally{mutex.ReleaseMutex();}});
            Require(entered.Wait(5000),"Fixture failed to reserve native slot.");WmiFanGuiGuardianHost.RequestStop(directory,"FIXTURE_WAIT_FOR_DRAIN");
            using var budget=new CancellationTokenSource(TimeSpan.FromSeconds(12));var waiting=raw.WaitForCompletedReleaseAsync(budget.Token);
            await Task.Delay(200);Require(!waiting.IsCompleted,"Unreturned native work was treated as completed.");
            drain.Set();await held;var proof=await waiting;
            Require(proof.GuardianLeaseRetired&&await raw.WaitForCompletedReleaseAsync(budget.Token)==proof,"Completed drain did not yield one repeatable proof.");
        }
        finally{drain.Set();if(held is not null)await held;await raw.DisposeAsync();}
        Console.WriteLine("PASS passive closure waits for actual native drain and child exit; no stop or native release replay.");
    }
}

internal static partial class ProductRuntimePerformanceSelfTest
{
    internal static async Task RunQualificationRuntimeChecksAsync()
    {
        foreach(var scenario in new[]{"independent","coupled","uncertain"})
        {
            var folder=Path.Combine(Path.GetTempPath(),"Victus-startup-qualification-"+Guid.NewGuid().ToString("N"));Directory.CreateDirectory(folder);
            var raw=new WmiFanGuiGuardianClient(fixture:true,fixtureDirectory:folder);
            var childField=typeof(WmiFanGuiGuardianClient).GetField("_child",BindingFlags.NonPublic|BindingFlags.Instance)!;
            childField.SetValue(raw,Process.GetCurrentProcess());using var owner=Process.GetCurrentProcess();
            var marker=Path.Combine(folder,"native-inflight.json");var uncertain=Path.Combine(folder,"native-uncertain.signal");
            var host=WmiFanGuiGuardianHost.RunAsync(["fixture","--session-dir",folder,"--owner-pid",owner.Id.ToString(),"--owner-start",owner.StartTime.ToUniversalTime().Ticks.ToString()],true,
                fixtureCtgpQualification:()=>
                {
                    File.WriteAllText(marker,"Fixture parent RPM read; no cTGP dispatch");
                    if(scenario=="uncertain")File.WriteAllText(uncertain,"Fixture unknown completion; must fence");
                    throw new InvalidOperationException("Fixture VBIOS qualification refused before cTGP dispatch.");
                });
            var p=RepairProfiles() with{CtgpEnabled=true,Functions=RepairProfiles().Functions! with
                {Ctgp=new(VictusFanControl.Product.ProductFunctionBinding.StartWithAutomatic,true),StopAutomaticOnCtgpFailure=scenario=="coupled"}};
            var f=new RepairFixture(p,wmi:true,wmiClient:raw);
            try
            {
                using var budget=new CancellationTokenSource(TimeSpan.FromSeconds(15));
                while(!File.Exists(Path.Combine(folder,"ready.json")))await Task.Delay(20,budget.Token);
                bool rejected=false;
                try{await f.Runtime.SelectFanModeAsync(VictusFanControl.Control.Adaptive.AdaptiveFanProductionMode.Automatic,p).WaitAsync(budget.Token);}
                catch(Exception error)when(error is IOException or InvalidOperationException){rejected=true;}
                Require(rejected==(scenario!="independent"),"Runtime ignored explicit cTGP coupling or stopped independent Automatic for an ordinary RPM read.");
                if(scenario=="independent")
                {
                    Require(f.Runtime.State.FanMode=="Automatic"&&!f.Runtime.State.LifecycleBlocked&&f.Runtime.State.FunctionRequests.Ctgp&&
                        f.Shared!.CtgpFaulted&&!host.IsCompleted&&raw.Ctgp is{Active:false,Managed:false,FailureKind:"QualificationRefused"},
                        "Startup erased the cTGP refusal, changed intent or lost independent fan control.");
                    // Repeating the same selection must remain local without reacquiring cTGP.
                    var reconcile=(Task)typeof(ProductRuntime).GetMethod("ReconcileAutomaticCtgpAsync",BindingFlags.NonPublic|BindingFlags.Instance)!.Invoke(f.Runtime,null)!;
                    await reconcile.WaitAsync(budget.Token);
                    Require(f.Runtime.State.FanMode=="Automatic"&&!host.IsCompleted,"A retained refusal stopped Automatic on reconciliation.");
                }
            }
            finally
            {
                File.Delete(marker);File.Delete(uncertain);WmiFanGuiGuardianHost.RequestStop(folder,"FIXTURE_COMPLETE");
                await host.WaitAsync(TimeSpan.FromSeconds(10));
                // The in-process host shares this test's PID; dispose it only
                // after its real Task ended, never wait for our own process exit.
                childField.SetValue(raw,null);await f.DisposeAsync();await raw.DisposeAsync();
            }
            using var report=JsonDocument.Parse(File.ReadAllText(Path.Combine(folder,"guardian-report.json")));
            Require(!report.RootElement.GetProperty("FixtureRequests").EnumerateArray().Any(r=>r.GetProperty("CommandType").GetInt32()==0x22),"Refused qualification dispatched cTGP policy.");
            Console.WriteLine("PASS startup qualification "+scenario+": concurrent RPM isolated, explicit failure policy respected, uncertain completion fenced, zero cTGP setters.");
        }
    }
    internal static async Task RunSuspendRuntimeChecksAsync()
    {
        var profiles=RepairProfiles();await using var f=new RepairFixture(profiles,wmi:true);
        await f.Runtime.SetPerformanceDomainAsync(true,true,profiles);f.Fresh();await f.Runtime.SetPerformanceDomainAsync(false,true,profiles);
        await f.Runtime.SetCtgpAsync(true);var cpu=f.Client.LastStatus!.CpuSession;var gpu=f.Client.LastStatus.GpuSession;
        f.Runtime.FenceLifecycle("fixture suspend");WmiFanGuiGuardianHost.RequestStop(f.Raw!.SessionDirectory,"FIXTURE_RELEASE_PENDING");
        try{await f.Runtime.ReleaseForLifecycleAsync("fixture suspend");}catch(AggregateException){}
        await f.Runtime.ConfirmLifecycleReleaseAsync(default);
        Require(f.Runtime.State.PerformanceLifecycleBlocked&&f.Runtime.State.FunctionRequests.Ctgp&&
            f.Client.LastStatus!.CpuSession==cpu&&f.Client.LastStatus.GpuSession==gpu,"Late lifecycle confirmation resumed prematurely or replaced peer ownership.");
        f.Runtime.ResumeTelemetry("fixture interactive resume");
        Require(!f.Runtime.State.PerformanceLifecycleBlocked&&f.Client.LastStatus!.CpuSession==cpu&&f.Client.LastStatus.GpuSession==gpu,
            "Proven cleanup did not resume telemetry while preserving healthy limits.");
        Console.WriteLine("PASS runtime late suspension cleanup: system fence retained until explicit resume, intent and exact healthy CPU/GPU sessions preserved.");
    }
}
