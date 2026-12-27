# Fixed read-only probe used by the opt-in sensor supervisor.
$ErrorActionPreference='Stop'
$kind='PROBE_KIND'
$seconds=PROBE_SECONDS
$parentId=PROBE_PARENT
if($kind -notin 'cpu','rpm'){throw 'Missing mode'}
$owner=Get-Process -Id $parentId
$mutex=[Threading.Mutex]::new($false,"Global\VictusLabReadOnly7-$kind")
if(!$mutex.WaitOne(0)){throw 'Sensor busy'}
$timer=[Diagnostics.Stopwatch]::StartNew()
function Assert-Free {
    if($owner.HasExited -or (Get-Process -Name 'VictusFanControl.App','VictusFanControl.PerformanceGuardian','VictusFanControl.Watchdog','OMENCommandCenter','OMENMon' -ErrorAction SilentlyContinue)){throw 'Owner active or parent gone'}
}
try {
    Assert-Free
    # Target qualification cannot depend on a responsive WMI provider.
    $board='HKLM:\HARDWARE\DESCRIPTION\System\BIOS'
    $processor='HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0'
    if((Get-ItemPropertyValue -LiteralPath $board -Name BaseBoardProduct) -ne '8C40' -or
       (Get-ItemPropertyValue -LiteralPath $board -Name BIOSVersion) -ne 'F.18' -or
       (Get-ItemPropertyValue -LiteralPath $processor -Name ProcessorNameString) -notmatch '\bi7-13700H\b'){throw 'Unqualified target'}
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VictusClock {
 [DllImport("kernel32.dll")] public static extern ulong GetTickCount64();
}
'@
    if($kind -eq 'cpu'){
        $bytes=[IO.File]::ReadAllBytes((Join-Path ([IO.Path]::GetDirectoryName($owner.Path)) 'IntelMSR.bin'))
        $sha=[Security.Cryptography.SHA256]::Create()
        try {$digest=[BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-','')} finally {$sha.Dispose()}
        if($digest -ne 'D6ED85D65AB17A22F813EF98207D6D537155EE2DED5976A21CB48413C9B92E5F'){throw 'Module mismatch'}
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VictusCpu {
 const string Lib=@"C:\Program Files\PawnIO\PawnIOLib.dll";
 static IntPtr h;
 [DllImport(Lib)] static extern int pawnio_open(out IntPtr handle);
 [DllImport(Lib)] static extern int pawnio_load(IntPtr handle,byte[] data,UIntPtr len);
 [DllImport(Lib)] static extern int pawnio_execute(IntPtr handle,string name,ulong[] input,UIntPtr len,[Out] ulong[] output,UIntPtr size,out UIntPtr returned);
 [DllImport(Lib)] static extern int pawnio_close(IntPtr handle);
 public static void Open(byte[] b){
   Marshal.ThrowExceptionForHR(pawnio_open(out h));
   Marshal.ThrowExceptionForHR(pawnio_load(h,b,(UIntPtr)b.Length));
 }
 public static void Close(){if(h!=IntPtr.Zero)Marshal.ThrowExceptionForHR(pawnio_close(h));}
 static ulong Read(ulong msr){
   var result=new ulong[1]; UIntPtr count;
   Marshal.ThrowExceptionForHR(pawnio_execute(h,"ioctl_read_msr",new ulong[]{msr},(UIntPtr)1,result,(UIntPtr)1,out count));
   if(count.ToUInt64()!=1)throw new Exception("short response");
   return result[0];
 }
 [DllImport("kernel32.dll")] static extern ulong GetTickCount64();
 static ulong retryAt;
 static ulong retryDelay=1000;
 static ulong OptionalLimits(ulong now){
   if(now<retryAt)return 0;
   try{
     ulong raw=Read(0x610);
     retryAt=0;
     retryDelay=1000;
     return raw;
   }catch(Exception){
     retryAt=now+retryDelay;
     retryDelay=Math.Min(30000UL,2*retryDelay);
     return 0;
   }
 }
 public static ulong[] Package(){
   var data=new ulong[]{Read(0x1a2),Read(0x1b1),Read(0x606),Read(0x611),0};
   // A failed optional read must never suppress temperature and energy.
   data[4]=OptionalLimits(GetTickCount64());
   return data;
 }
}
'@
        Assert-Free
        [VictusCpu]::Open($bytes)
    } else {
        Add-Type -AssemblyName System.Management
        $bios=[wmi]'\\.\root\wmi:hpqBIntM.InstanceName="ACPI\\PNP0C14\\0_0"'
        $data=([wmiclass]'\\.\root\wmi:hpqBDataIn').CreateInstance()
        $data.Sign=[byte[]](83,69,67,85)
        $data.Command=[uint32]0x20008
        $data.CommandType=[uint32]0x2d
        $data.Size=[uint32]4
        $data.hpqBData=[byte[]](0,0,0,0)
        $params=$bios.GetMethodParameters('hpqBIOSInt128')
        $params.InData=$data
    }
    [Console]::WriteLine('ready')
    while([Console]::ReadLine() -eq 'read'){
        if($timer.Elapsed.TotalSeconds -ge $seconds){
            [Console]::WriteLine('done')
            break
        }
        Assert-Free
        # TEST_FAILURE_AT_READ_BOUNDARY
        $at=[VictusClock]::GetTickCount64()
        if($kind -eq 'cpu'){
            $v=[VictusCpu]::Package()
        }else{
            $out=$bios.InvokeMethod('hpqBIOSInt128',$params,$null).OutData
            if($null -eq $out.rwReturnCode -or $out.rwReturnCode -ne 0 -or $out.Data.Length -lt 2){throw 'Bad HP response'}
            $v=@($out.Data[0],$out.Data[1])
        }
        [Console]::WriteLine("$at "+($v -join ' '))
        [Console]::Out.Flush()
    }
 }catch{
    [Console]::Error.WriteLine($_.Exception.Message)
    [Console]::WriteLine('fault')
}finally{
    if('VictusCpu' -as [type]){[VictusCpu]::Close()}
    $mutex.ReleaseMutex()
    $mutex.Dispose()
}