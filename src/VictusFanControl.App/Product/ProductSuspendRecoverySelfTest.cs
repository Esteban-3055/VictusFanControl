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
            await RefusedCtgpFanReceiptAsync();
            foreach(var scenario in new[]{"valid","foreign-command","native-uncertain"})await ClosedScopedReceiptAsync(scenario);
            await WaitForNativeCompletionAsync();
            await ProductRuntimePerformanceSelfTest.RunSuspendRuntimeChecksAsync();
            Console.WriteLine("PASS suspension recovery: refused unowned cTGP, exact scoped/final evidence, pending native drain, coalesced late confirmation, fresh resume, no desktop or hardware control.");
            return 0;
        }
        catch(Exception error){Console.Error.WriteLine(error);return 1;}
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
    private static async Task RefusedCtgpFanReceiptAsync()
    {
        var folder=Path.Combine(Path.GetTempPath(),"Victus-suspend-refused-"+Guid.NewGuid().ToString("N"));Directory.CreateDirectory(folder);
        using var owner=Process.GetCurrentProcess();var raw=new WmiFanGuiGuardianClient(fixture:true,fixtureDirectory:folder);
        typeof(WmiFanGuiGuardianClient).GetField("_child",BindingFlags.NonPublic|BindingFlags.Instance)!.SetValue(raw,Process.GetCurrentProcess());
        using var stop=new CancellationTokenSource();
        var pulse=Task.Run(async()=>{try{while(true){raw.Heartbeat();await Task.Delay(50,stop.Token);}}catch(OperationCanceledException)when(stop.IsCancellationRequested){}});
        var host=WmiFanGuiGuardianHost.RunAsync(["fixture","--session-dir",folder,"--owner-pid",owner.Id.ToString(),"--owner-start",owner.StartTime.ToUniversalTime().Ticks.ToString()],true,
            fixtureCtgpQualification:()=>throw new InvalidOperationException("Fixture unowned compatibility refusal"));
        try
        {
            using var budget=new CancellationTokenSource(TimeSpan.FromSeconds(12));
            while(!File.Exists(Path.Combine(folder,"ready.json")))await Task.Delay(20,budget.Token);
            raw.BeginFanSession();raw.PersistIntent(30);
            try{await raw.SetCtgpAsync(true,budget.Token);throw new InvalidOperationException("Qualification fixture did not refuse.");}catch(IOException){}
            var receipt=await raw.ReleaseFanDomainAsync(budget.Token);
            Require(receipt is{FanDomainReleased:true,ReleaseRequestAccepted:true,LegacyDefaultRequestAccepted:true}&&raw.Ctgp is{Managed:false,Active:false,Failure:not null}&&!host.IsCompleted,
                "An unowned cTGP refusal invalidated confirmed fan cleanup or erased the fault.");
            var reply=CtgpPublication.TryRead<WmiFanDomainReply>(Path.Combine(folder,"fan-domain-reply.json"))!;
            Require(!raw.FanReplyMatches(reply with{OwnerPid=owner.Id+1},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{FanSession=Guid.NewGuid()},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Utc=DateTimeOffset.UtcNow.AddSeconds(10)},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Utc=DateTimeOffset.UtcNow.AddSeconds(-6)},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{Ctgp=reply.Ctgp with{Managed=true}},reply.Id,owner,folder,true,true)&&
                !raw.FanReplyMatches(reply with{ReleaseRequestAccepted=false},reply.Id,owner,folder,true,true),"Fan receipt admitted foreign, stale, owned or incomplete evidence.");
            var marker=Path.Combine(folder,"native-inflight.json");File.WriteAllText(marker,"fixture uncertainty");
            try{Require(!raw.FanReplyMatches(reply,reply.Id,owner,folder,true,true),"Pending native work was ignored.");}finally{File.Delete(marker);}
        }
        finally{WmiFanGuiGuardianHost.RequestStop(folder,"FIXTURE_COMPLETE");await host.WaitAsync(TimeSpan.FromSeconds(10));stop.Cancel();await pulse;await raw.DisposeAsync();}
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
