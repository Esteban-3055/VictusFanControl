namespace VictusFanControl.App;

internal static partial class ProductGuiSelfTest
{
    // Invoked by the existing GUI suite on the CI desktop, not by the local
    // headless suspension entry. Every runtime here is a recording fixture.
    private static void TestLateLifecycleRecovery(Action<bool,string> require)
    {
        foreach(var scenario in new[]{"confirmed","uncertain","new-boundary","late-after-timeout"})
        {
            var runtime=new RecordingRuntime{ReleaseFailure="Initial wait ended before cleanup",LateReleaseProof=new(TaskCreationOptions.RunContinuationsAsynchronously)};
            using var form=new ProductForm("fixture://late-power-release",fixture:runtime,fixtureProfiles:new());form.Show();Application.DoEvents();
            var settlement=(ProductLifecycleReleaseRecovery)typeof(ProductForm).GetField("_lateLifecycleRelease",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance)!.GetValue(form)!;
            long tick=0;settlement.Clock=()=>tick;
            var off=form.HandlePowerEventAsync(0x8013,0);PumpUntil(()=>off.IsCompleted,"Initial lifecycle fixture did not fail.");
            require(off.IsFaulted&&runtime.Releases==1,"Fixture did not retain its failed cleanup task.");
            var on=form.HandlePowerEventAsync(0x8013,1);var duplicate=form.HandlePowerEventAsync(18);
            PumpUntil(()=>runtime.LateReleaseConfirmations==1,"Late confirmation did not begin.");
            require(!on.IsCompleted&&runtime.Resumes==0&&runtime.Releases==1,"Resume bypassed pending proof or replayed release.");
            if(scenario=="new-boundary")_ = form.HandlePowerEventAsync(0x8013,0);
            if(scenario is "uncertain" or "late-after-timeout")runtime.LateReleaseProof!.SetException(new IOException("Native work still pending"));
            else runtime.LateReleaseProof!.SetResult();
            PumpUntil(()=>on.IsCompleted&&duplicate.IsCompleted,"Late confirmation did not drain.");
            require(runtime.Resumes==(scenario=="confirmed"?1:0)&&runtime.LateReleaseConfirmations==1,"Uncertain/stale boundary resumed or duplicated confirmation.");
            if(scenario=="new-boundary")
            {
                var latest=form.HandlePowerEventAsync(0x8013,1);PumpUntil(()=>latest.IsCompleted,"Latest display boundary did not settle.");
                require(runtime.Resumes==1&&runtime.Releases==1,"A new boundary lost valid cleanup or replayed release.");
            }
            if(scenario=="late-after-timeout")
            {
                tick=10000;runtime.LateReleaseProof=new(TaskCreationOptions.RunContinuationsAsynchronously);
                runtime.StateOverride=runtime.State with{LifecycleReleaseConfirmationReady=true};form.PresentationTick();
                PumpUntil(()=>runtime.LateReleaseConfirmations==2,"A newly completed receipt did not schedule passive confirmation.");
                require(runtime.Resumes==0,"Ready presentation was treated as native proof.");
                runtime.LateReleaseProof.SetResult();PumpUntil(()=>runtime.Resumes==1,"Late cleanup did not resume without another sleep cycle.");
                require(runtime.Releases==1,"Periodic confirmation replayed a release.");
            }
            var exit=form.RequestExitAsync();PumpUntil(()=>exit.IsCompleted,"Lifecycle proof fixture did not close.");
            require(runtime.Disposals==1,"Lifecycle proof fixture duplicated disposal.");
        }
        Console.WriteLine("PASS Form lifecycle recovery: delayed exact proof, duplicate resume coalesced, uncertainty fenced, new display boundary respected, zero native commands.");
    }
}
