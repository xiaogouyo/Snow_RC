using System;
using System.IO;
using Microsoft.Win32;
using System.Security.AccessControl;
using System.Security.Principal;

namespace SnowRC.Setup {
internal static class InstallerTests {
    private static void Check(bool value,string message){if(!value)throw new Exception(message);}
    internal static void Run(string requested){
        string root=Path.GetFullPath(requested);
        if(Directory.Exists(root))throw new IOException("Tests require a new, empty test root.");
        Directory.CreateDirectory(root);
        Scope scope=new Scope{Desktop=Path.Combine(root,"desktop"),Programs=Path.Combine(root,"startmenu"),RegistryPath=@"Software\SnowRC\InstallerTests\"+Guid.NewGuid().ToString("N")};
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
        }
        File.WriteAllText(Path.Combine(install,"SnowRC.exe"),"previous-version");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath,true))key.SetValue("DisplayVersion","previous-test-version");
        byte[] oldLink=File.ReadAllBytes(Path.Combine(scope.Desktop,"SnowRC.lnk"));
        rejected=false;try{InstallerCore.Install(install,true,scope,delegate{},delegate{throw new IOException("forced transaction failure");});}catch(IOException){rejected=true;}
        Check(rejected&&File.ReadAllText(Path.Combine(install,"SnowRC.exe"))=="previous-version","Rollback failed");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))Check((string)key.GetValue("DisplayVersion")=="previous-test-version","Registration rollback failed");
        Check(Convert.ToBase64String(File.ReadAllBytes(Path.Combine(scope.Desktop,"SnowRC.lnk")))==Convert.ToBase64String(oldLink),"Shortcut rollback failed");
        InstallerCore.Install(install,true,scope,delegate{});
        Check(InstallerCore.HashFile(Path.Combine(install,"SnowRC.exe"))==BuildInfo.PayloadHash,"Upgrade failed");
        File.WriteAllText(Path.Combine(install,"user-file.txt"),"must survive");
        InstallerCore.Shortcut(Path.Combine(scope.Programs,"SnowRC.lnk"),Path.Combine(unrelated,"keep.txt"));
        InstallerCore.Uninstall(install,scope);
        Check(File.ReadAllText(Path.Combine(install,"user-file.txt"))=="must survive","Uninstall removed unrelated data");
        Check(!File.Exists(Path.Combine(install,"SnowRC.exe"))&&!File.Exists(Path.Combine(scope.Desktop,"SnowRC.lnk")),"Uninstall incomplete");
        Check(!File.Exists(Path.Combine(install,"snowrc-cli.exe")),"CLI uninstall incomplete");
        Check(File.Exists(Path.Combine(scope.Programs,"SnowRC.lnk")),"User-modified shortcut must be preserved");
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))Check(key==null,"Uninstall registration remains");
        Console.WriteLine("Installer PASS: payload hash, path rejection, clean install, shortcuts, registration, lock rejection, rollback, upgrade, scoped uninstall");
    }
}
}
