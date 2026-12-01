namespace VictusFanControl.App;

/// <summary>Coalesces passive late confirmation of one exact failed lifecycle task.</summary>
internal sealed class ProductLifecycleReleaseRecovery
{
    private readonly object _sync=new();
    private Task? _release,_settling;
    private long _startedAt;
    internal Func<long> Clock {get;set;}=()=>Environment.TickCount64;
    internal Task SettleAsync(Task release,Func<Task> confirm)
    {
        if(release.IsCompletedSuccessfully)return release;
        lock(_sync)
        {
            var now=Clock();
            if(ReferenceEquals(release,_release)&&_settling is{} prior&&
                (!prior.IsCompleted||prior.IsCompletedSuccessfully||now>=_startedAt&&now-_startedAt<10000))return prior;
            _release=release;_startedAt=now;
            return _settling=Task.Run(async()=>
            {
                try{await release.ConfigureAwait(false);}
                catch{await confirm().ConfigureAwait(false);}
            });
        }
    }
}
