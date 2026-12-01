using System.Diagnostics;
using System.Reflection;
using VictusFanControl.Control.Adaptive;
using VictusFanControl.Hardware.Hp;
using VictusFanControl.Performance;
using VictusFanControl.Product;

namespace VictusFanControl.App;

internal static partial class ProductRuntimePerformanceSelfTest
{
    internal static async Task<int> RunAuditRegressionChecksAsync()
    {
        try
        {
            UnownedRefusalsAreTyped();
            await LiveCtgpRetryAndOffAsync();
            await StartupSelectionsSurviveAsync();
            await ScopedOwnerConfirmationAsync();
            await ScopedSourceFailureIsObservedAsync();
            Console.WriteLine("PASS audit runtime regressions: typed unsent refusals, live shared-child retry, safe manual retry budget, immediate OFF, startup overrides, scoped healthy-peer admission and ownership fences; fixture IO only.");
            return 0;
        }
        catch(Exception error){Console.Error.WriteLine(error);return 1;}
    }
    private static void UnownedRefusalsAreTyped()
    {
        foreach(var badAdapter in new[]{true,false})
        {
            int setters=0,intents=0;
            var c=new Hp8C40CtgpControl(request=>
            {
                if(request.CommandType==0x22)setters++;
                var data=new byte[request.OutputSize];
                if(request.CommandType==0x28)data[0]=(byte)(badAdapter?65:200);
                return new(0,data);
            },()=>true,()=>{},()=>intents++);
            bool refused=false;
            try{c.Apply(true);}catch(CtgpQualificationRejectedException error){refused=true;c.Fail(error,"Apply");}
            Require(refused&&setters==0&&intents==0&&!c.NeedsRestore&&c.Status.FailureKind=="QualificationRefused",
                "Unowned adapter/baseline refusal lost its unsent classification.");
        }
    }
    private static async Task LiveCtgpRetryAndOffAsync()
    {
        await using var f=new RepairFixture(RepairProfiles(),wmi:true);
        long now=0;f.Shared!.RecoveryClock=()=>now;
        await f.Runtime.SetCtgpAsync(true);await f.Raw!.SetCtgpAsync(false,default);
        f.Shared.CanRestartAfterFailure=()=>false; // A current fan owner needs no new guardian.
        var retry=(ProductFunctionRetry)typeof(ProductWmiLifetime).GetField("_retry",BindingFlags.Instance|BindingFlags.NonPublic)!.GetValue(f.Shared)!;
        retry.Failed("Synthetic confirmed read failure",now);now=10000;await f.Shared.ReconcileAsync();
        Require(f.Raw.Ctgp is{Active:true}&&!retry.State.Pending,"A current shared guardian could not retry beside Custom fans.");
        await f.Raw.SetCtgpAsync(false,default);retry.Cancel();retry.Failed("Synthetic safe failure",now);
        for(int i=0;i<3;i++){now=retry.State.RetryAtTick!.Value;Require(retry.TryBegin(now,true),"Retry setup failed.");retry.Failed("Synthetic safe failure",now);}
        await f.Runtime.SetCtgpAsync(true);
        Require(f.Raw.Ctgp is{Active:true}&&!retry.State.Pending&&retry.State.Attempts==0,"Explicit ON did not renew a confirmed safe exhausted retry.");
        await f.Raw.SetCtgpAsync(false,default);retry.Failed("Synthetic safe failure",now);
        var commands=(SemaphoreSlim)typeof(ProductRuntime).GetField("_commands",BindingFlags.Instance|BindingFlags.NonPublic)!.GetValue(f.Runtime)!;
        await commands.WaitAsync();Task? off=null;
        try
        {
            off=f.Runtime.SetCtgpAsync(false);
            Require(!off.IsCompleted&&!f.Shared.CtgpWanted,"OFF waited for an unrelated queue before withdrawing cTGP intent.");
            now+=100000;await f.Shared.ReconcileAsync();
            Require(f.Raw.Ctgp is{Active:false},"A retry activated after explicit OFF.");
        }
        finally{commands.Release();if(off is not null)await off;}
    }
    private static async Task StartupSelectionsSurviveAsync()
    {
        var p=RepairProfiles() with{Functions=new ProductFunctionPolicies().Unlinked() with
        {CpuLimits=new(ProductFunctionBinding.StartWithAutomatic,true),GpuClocks=new(ProductFunctionBinding.StartWithAutomatic,true)}};
        await using var f=new RepairFixture(p);
        await f.Runtime.SetPerformanceDomainAsync(true,false,p);
        await f.Runtime.SelectFanModeAsync(AdaptiveFanProductionMode.Automatic,p,ProductFunctionEntryReason.ApplicationStartup);
        await f.Reconcile();
        Require(f.Runtime.State.FanMode=="Automatic"&&!f.Runtime.State.FunctionRequests.CpuLimits&&f.Runtime.State.FunctionRequests.GpuClocks,
            "Pending Automatic cancelled, replayed CPU ON, or lost the other selected domain.");
    }
    private static async Task ScopedOwnerConfirmationAsync()
    {
        var p=RepairProfiles();await using var f=new RepairFixture(p);
        await f.Runtime.SetPerformanceDomainAsync(true,true,p);await f.Runtime.SetPerformanceDomainAsync(false,true,p);
        var original=f.Client.LastStatus!;
        foreach(var cpuFailed in new[]{true,false})
        {
            var failed=original with{CpuState=cpuFailed?"Failed":"Active",GpuState=cpuFailed?"ActiveUnverified":"Failed",
                RuntimeFailure="Synthetic domain failure",CpuRuntimeFailure=cpuFailed?"local":null,GpuRuntimeFailure=cpuFailed?null:"local",
                DomainIsolationKnown=true,SourceRuntimeActive=true};
            typeof(PerformanceGuardianClient).GetProperty("LastStatus",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(f.Client,failed);
            var config=f.Client.AppliedConfiguration!;
            var healthy=cpuFailed?config with{AcGpuMaximumMHz=config.AcGpuMaximumMHz-1}:config with{AcPl1Watts=config.AcPl1Watts-1};
            var unhealthy=cpuFailed?config with{AcPl1Watts=config.AcPl1Watts-1}:config with{AcGpuMaximumMHz=config.AcGpuMaximumMHz-1};
            Require(f.Client.OwnerSessionConfirmed&&!f.Client.LimitsActive&&f.Client.CanUpdateConfiguration(healthy)&&!f.Client.CanUpdateConfiguration(unhealthy),
                "Health, ownership and healthy-peer update admission were not separated.");
            f.Fresh();Require(f.Runtime.State.PerformanceSessionConfirmed,"Independent fan startup still required all domains healthy.");
            var gate=new ProductStartupAutomatic(0);var state=f.Runtime.State;
            bool accepted=false;
            for(int i=0;i<3;i++){var at=DateTimeOffset.UtcNow.AddSeconds(i);accepted=gate.Observe(state with{Snapshot=Sample() with{Timestamp=at}},at,i*1100);}
            Require(accepted,"Independent startup still blocked a scoped local failure.");
            foreach(var bad in new[]{failed with{DomainIsolationKnown=false},failed with{SharedRuntimeFailure="unknown shared completion"},
                failed with{CpuRuntimeFailure=null,GpuRuntimeFailure=null},failed with{SourceRuntimeActive=false},failed with{CpuSession=Guid.Empty}})
            {
                typeof(PerformanceGuardianClient).GetProperty("LastStatus",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(f.Client,bad);
                Require(!f.Client.OwnerSessionConfirmed&&!f.Client.CanUpdateConfiguration(healthy),"Unknown ownership, shared error or lifecycle fence was bypassed.");
            }
        }
        typeof(PerformanceGuardianClient).GetProperty("LastStatus",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(f.Client,original);
    }
    private static async Task ScopedSourceFailureIsObservedAsync()
    {
        var p=RepairProfiles();await using var f=new RepairFixture(p);f.Runtime.FunctionRecoveryClock=()=>0;
        await f.Runtime.SetPerformanceDomainAsync(true,true,p);await f.Runtime.SetPerformanceDomainAsync(false,true,p);
        var original=f.Client.LastStatus!;
        foreach(var cpu in new[]{true,false})
        {
            var observed=original with{DomainIsolationKnown=true,SourceRuntimeActive=true,RuntimeFailure="Synthetic source refusal",
                CpuRuntimeFailure=cpu?"CPU source refusal":null,GpuRuntimeFailure=cpu?null:"GPU source refusal"};
            typeof(PerformanceGuardianClient).GetProperty("LastStatus",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(f.Client,observed);
            await f.Reconcile();
            var function=cpu?ProductFunction.CpuLimits:ProductFunction.GpuClocks;var peer=cpu?ProductFunction.GpuClocks:ProductFunction.CpuLimits;
            Require(f.Runtime.State.FunctionFaults.Get(function)&&!f.Runtime.State.FunctionFaults.Get(peer),
                "A scoped source failure with an Active domain was ignored or faulted its healthy peer.");
            typeof(PerformanceGuardianClient).GetProperty("LastStatus",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(f.Client,original);
            await f.Runtime.SetPerformanceDomainAsync(cpu,true,p);
        }
    }
}

internal static class ProductAuditGuiSelfTest
{
    private static void Require(bool condition,string detail){if(!condition)throw new InvalidOperationException(detail);}
    internal static int Run()
    {
        var root=Path.Combine(Path.GetTempPath(),"Victus-audit-ui-"+Guid.NewGuid().ToString("N"));
        try
        {
            ProductAutomaticRecoverySelfTest.Run(Require);
            var gate=new ProductAutomaticRecovery();var state=new ProductRuntimeState{Runtime="Faulted",LifecycleBlocked=true};
            Require(!gate.TakeSessionRequest(state,0)&&gate.TakeSessionRequest(state,10000),"Faulted state did not trigger supervisor recovery.");
            gate=new();bool triggered=false;
            for(long at=0;at<=15000;at+=1000)triggered|=gate.TakeSessionRequest(state with{Runtime=at%6000==0?"Recovering":"Faulted"},at);
            Require(triggered,"Short unsuccessful recovery intervals reset the persistent fault episode.");
            foreach(var visible in new[]{1,2})
            {
                var runtime=new ProductGuiSelfTest.RecordingRuntime();using var form=new ProductForm("fixture://dimmed",fixture:runtime,fixtureProfiles:new(),restartDirectory:root);
                Complete(form.HandlePowerEventAsync(0x8013,0));Complete(form.HandlePowerEventAsync(0x8013,visible));
                Require(runtime.Releases==1&&runtime.Resumes==1&&!form.Visible,"Dimmed/On did not resume exactly once or fixture became visible.");
                Drain(form);
            }
            foreach(var display in new[]{false,true})foreach(var earlyWake in new[]{false,true})
                InterruptedInventory(root,display,earlyWake);
            var old=new ProductGuiSelfTest.RecordingRuntime();using(var form=new ProductForm("fixture://pending-functions",fixture:old,fixtureProfiles:new(),restartDirectory:root))
            {
                var pending=new ProductStartupAutomatic(0);
                typeof(ProductForm).GetField("_startupAutomatic",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(form,pending);
                form.HandleCommand("function-0-off");
                Require(!pending.Cancelled&&!pending.Finished&&!form.Visible,"A function request cancelled pending Automatic.");Drain(form);
            }
            Console.WriteLine("PASS hidden UI audit: no shown forms, dimmed resume, early recovery interruption with ordered cleanup and retained wake, per-function intent preserves pending Automatic.");
            return 0;
        }
        catch(Exception error){Console.Error.WriteLine(error);return 1;}
        finally{Wait(()=>!OptionalDiagnosticExport.Pending);}
    }
    private static void InterruptedInventory(string root,bool display,bool earlyWake)
    {
        var runtime=new ProductGuiSelfTest.RecordingRuntime();using var form=new ProductForm("fixture://early-recovery",fixture:runtime,fixtureProfiles:new(),restartDirectory:root);
        using var read=new ManualResetEventSlim();using var release=new ManualResetEventSlim();int factories=0;
        form.RecoveryRuntimeFactory=_=>{factories++;return Task.FromResult<IProductRuntime>(new ProductGuiSelfTest.RecordingRuntime());};
        form.RecoverySelectionReader=()=>{read.Set();if(!release.Wait(10000))throw new TimeoutException();return new(Guid.Empty,Guid.Empty);};
        var recover=form.ForceSessionRecoveryAsync(true);Wait(()=>read.IsSet);
        Complete(form.HandlePowerEventAsync(display?0x8013:4,display?0:null));
        if(earlyWake)Complete(form.HandlePowerEventAsync(display?0x8013:18,display?2:null));
        release.Set();Complete(recover);
        Require(runtime.Releases==1&&runtime.Disposals==0&&factories==0&&runtime.Resumes==(earlyWake?1:0),"Early interruption skipped cleanup or lost a pending wake.");
        if(!earlyWake)Complete(form.HandlePowerEventAsync(display?0x8013:18,display?2:null));
        Require(runtime.Resumes==1&&!form.Visible,"Wake resumed without exact cleanup, repeated, or displayed a window.");Drain(form);
    }
    private static void Drain(ProductForm form)
    {
        typeof(ProductForm).GetField("_closing",BindingFlags.Instance|BindingFlags.NonPublic)!.SetValue(form,true);
        ((System.Windows.Forms.Timer)typeof(ProductForm).GetField("_presentationTimer",BindingFlags.Instance|BindingFlags.NonPublic)!.GetValue(form)!).Stop();
        Complete((Task)typeof(ProductForm).GetMethod("ShutdownRuntimeAsync",BindingFlags.Instance|BindingFlags.NonPublic)!.Invoke(form,[false,false])!);
    }
    private static void Wait(Func<bool> done)
    {var clock=Stopwatch.StartNew();while(!done()){if(clock.Elapsed>TimeSpan.FromSeconds(20))throw new TimeoutException("Hidden audit fixture did not drain.");Application.DoEvents();Thread.Sleep(5);}}
    private static void Complete(Task task){Wait(()=>task.IsCompleted);task.GetAwaiter().GetResult();}
}
