using System;
using System.IO;
using Microsoft.Win32;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Diagnostics;
using System.Threading;

namespace SnowRC.Setup {
internal static class InstallerTests {
    private static void Check(bool value,string message){if(!value)throw new Exception(message);}
    private static void WaitReady(string file) {
        for(int i=0;i<100&&!File.Exists(file);i++)Thread.Sleep(30);
        Check(File.Exists(file),"Process helper did not become ready");
    }
    private static void AutoCloseTests(string root,string install,Scope scope) {
        string source=Path.Combine(root,"sleeper.cs"),helper=Path.Combine(root,"sleeper.exe");
        File.WriteAllText(source,"using System;using System.IO;using System.Threading;class Hold{static void Main(string[] args){File.WriteAllText(args[0],\"ready\");Thread.Sleep(600000);}}");
        string compiler=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),@"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
        using(Process build=Process.Start(new ProcessStartInfo(compiler,"/nologo /target:winexe /out:\""+helper+"\" \""+source+"\""){UseShellExecute=false,CreateNoWindow=true})) {
            Check(build.WaitForExit(30000)&&build.ExitCode==0,"Process helper compilation failed");
        }
        string other=Path.Combine(root,"other app");Directory.CreateDirectory(other);
        string otherApp=Path.Combine(other,"SnowRC.exe");File.Copy(helper,otherApp);
        string installedApp=Path.Combine(install,"SnowRC.exe");File.Copy(helper,installedApp,true);
        string config=Path.Combine(install,"settings.json");File.WriteAllText(config,"preserve-settings");
        string ready=Path.Combine(root,"old-ready"),otherReady=Path.Combine(root,"other-ready");
        using(Process old=Process.Start(new ProcessStartInfo(installedApp,"\""+ready+"\""){UseShellExecute=false,CreateNoWindow=true}))
        using(Process unrelated=Process.Start(new ProcessStartInfo(otherApp,"\""+otherReady+"\""){UseShellExecute=false,CreateNoWindow=true})) {
            try {
                WaitReady(ready);WaitReady(otherReady);
                InstallerCore.Install(install,true,scope,delegate{});
                Check(old.WaitForExit(3000),"Old installed process was not closed");
                Check(!unrelated.HasExited,"Unrelated same-name process was terminated");
                Check(InstallerCore.HashFile(installedApp)==BuildInfo.PayloadHash,"Running upgrade did not replace old binary");
                Check(File.ReadAllText(config)=="preserve-settings","Upgrade changed config");
            }finally{
                if(!old.HasExited){old.Kill();old.WaitForExit();}
                if(!unrelated.HasExited){unrelated.Kill();unrelated.WaitForExit();}
            }
        }
    }
    internal static void Run(string requested){
        string root=Path.GetFullPath(requested);
        if(Directory.Exists(root))throw new IOException("Tests require a new, empty test root.");
        Directory.CreateDirectory(root);
        Scope scope=new Scope{CloseTimeoutMilliseconds=200,Desktop=Path.Combine(root,"desktop"),Programs=Path.Combine(root,"startmenu"),RegistryPath=@"Software\SnowRC\InstallerTests\"+Guid.NewGuid().ToString("N")};
        Directory.CreateDirectory(scope.Desktop);
        string install=Path.Combine(root,"installed path 安装");
        InstallerCore.VerifyPayload();
        Check(InstallerCore.DefaultPath==@"C:\SnowRC","Default install must be on C drive");
        bool rejected=false;try{InstallerCore.NormalizePath(Path.GetPathRoot(root));}catch(IOException){rejected=true;}Check(rejected,"Root must be rejected");
        string unrelated=Path.Combine(root,"unrelated");Directory.CreateDirectory(unrelated);File.WriteAllText(Path.Combine(unrelated,"keep.txt"),"keep");
        rejected=false;try{InstallerCore.CheckDirectory(unrelated);}catch(IOException){rejected=true;}Check(rejected&&File.ReadAllText(Path.Combine(unrelated,"keep.txt"))=="keep","Non-owned directory must remain intact");
        System.Threading.Tasks.Task.Run(delegate{InstallerCore.Install(install,true,scope,delegate{});}).GetAwaiter().GetResult();
        Check(InstallerCore.HashFile(Path.Combine(install,"SnowRC.exe"))==BuildInfo.PayloadHash,"Installed hash mismatch");
        Check(InstallerCore.HashFile(Path.Combine(install,"snowrc-cli.exe"))==BuildInfo.CliHash,"Installed CLI hash mismatch");
        DirectorySecurity permissions=Directory.GetAccessControl(install);
        Check(permissions.AreAccessRulesProtected,"Client folder must not inherit other-user write access");
        var rules=permissions.GetAccessRules(true,true,typeof(SecurityIdentifier));
        Check(rules.Count==3,"Only owner, SYSTEM and Administrators may access the private client folder");
        foreach(FileSystemAccessRule rule in rules) {
            SecurityIdentifier sid=(SecurityIdentifier)rule.IdentityReference;
            Check(sid.Equals(WindowsIdentity.GetCurrent().User)||sid.IsWellKnown(WellKnownSidType.LocalSystemSid)||sid.IsWellKnown(WellKnownSidType.BuiltinAdministratorsSid),"Unexpected client folder principal");
            Check(rule.AccessControlType==AccessControlType.Allow&&rule.FileSystemRights==FileSystemRights.FullControl,"Unexpected client folder access mask");
        }
        Check(File.Exists(Path.Combine(scope.Desktop,"SnowRC.lnk"))&&File.Exists(Path.Combine(scope.Programs,"SnowRC.lnk")),"Shortcuts missing");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))Check(key!=null&&(string)key.GetValue("DisplayVersion")==BuildInfo.Version,"Registration missing");
        using(FileStream locked=new FileStream(Path.Combine(install,"SnowRC.exe"),FileMode.Open,FileAccess.Read,FileShare.None)){
            rejected=false;try{InstallerCore.CheckDirectory(install);}catch(IOException){rejected=true;}Check(rejected,"Locked app must be rejected");
            rejected=false;try{InstallerCore.Install(install,true,scope,delegate{});}catch(IOException){rejected=true;}Check(rejected,"Unrelated file lock must not delete the old install");
        }
        AutoCloseTests(root,install,scope);
        File.WriteAllText(Path.Combine(install,"SnowRC.exe"),"previous-version");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath,true))key.SetValue("DisplayVersion","previous-test-version");
        byte[] oldLink=File.ReadAllBytes(Path.Combine(scope.Desktop,"SnowRC.lnk"));
        rejected=false;try{InstallerCore.Install(install,true,scope,delegate{},delegate{throw new IOException("forced transaction failure");});}catch(IOException){rejected=true;}
        Check(rejected&&File.ReadAllText(Path.Combine(install,"SnowRC.exe"))=="previous-version","Rollback failed");
        Check(File.ReadAllText(Path.Combine(install,"settings.json"))=="preserve-settings","Rollback changed configuration");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))Check((string)key.GetValue("DisplayVersion")=="previous-test-version","Registration rollback failed");
        Check(Convert.ToBase64String(File.ReadAllBytes(Path.Combine(scope.Desktop,"SnowRC.lnk")))==Convert.ToBase64String(oldLink),"Shortcut rollback failed");
        InstallerCore.Install(install,true,scope,delegate{});
        Check(InstallerCore.HashFile(Path.Combine(install,"SnowRC.exe"))==BuildInfo.PayloadHash,"Upgrade failed");
        Check(File.ReadAllText(Path.Combine(install,"settings.json"))=="preserve-settings","Reinstall changed configuration");
        File.WriteAllText(Path.Combine(install,"user-file.txt"),"must survive");
        InstallerCore.Shortcut(Path.Combine(scope.Programs,"SnowRC.lnk"),Path.Combine(unrelated,"keep.txt"));
        InstallerCore.Uninstall(install,scope);
        Check(File.ReadAllText(Path.Combine(install,"user-file.txt"))=="must survive","Uninstall removed unrelated data");
        Check(!File.Exists(Path.Combine(install,"SnowRC.exe"))&&!File.Exists(Path.Combine(scope.Desktop,"SnowRC.lnk")),"Uninstall incomplete");
        Check(!File.Exists(Path.Combine(install,"snowrc-cli.exe")),"CLI uninstall incomplete");
        Check(File.Exists(Path.Combine(scope.Programs,"SnowRC.lnk")),"User-modified shortcut must be preserved");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))Check(key==null,"Uninstall registration remains");
        string moved=Path.Combine(root,"moved install"),oldFolder=Path.Combine(root,"old install");
        Directory.CreateDirectory(oldFolder);Directory.CreateDirectory(moved);
        foreach(string folder in new[]{oldFolder,moved})File.WriteAllText(Path.Combine(folder,InstallerCore.Marker),InstallerCore.Identity+"\n");
        File.WriteAllText(Path.Combine(oldFolder,"SnowRC.exe"),"old program");
        File.WriteAllText(Path.Combine(oldFolder,"prefs.json"),"keep prefs");
        Directory.CreateDirectory(Path.Combine(oldFolder,"logs"));File.WriteAllText(Path.Combine(oldFolder,"logs","keep.log"),"keep log");
        File.WriteAllText(Path.Combine(moved,"SnowRC.exe"),"new program");
        InstallerCore.CleanupPrevious(oldFolder,moved);
        Check(!File.Exists(Path.Combine(oldFolder,"SnowRC.exe")),"Old program was not removed");
        Check(File.ReadAllText(Path.Combine(oldFolder,"prefs.json"))=="keep prefs"&&File.Exists(Path.Combine(oldFolder,"logs","keep.log")),"Migration cleanup removed configuration or logs");
        Check(File.ReadAllText(Path.Combine(moved,"SnowRC.exe"))=="new program","Migration cleanup touched new program");
        Console.WriteLine("Installer PASS: payload hash, path rejection, clean install, exact-process auto-close, unrelated-process isolation, configuration retention, shortcuts, registration, lock rejection, rollback, upgrade, migration cleanup, scoped uninstall");
    }
}
}
