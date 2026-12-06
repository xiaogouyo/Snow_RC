using System;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Reflection;
using System.Security.Cryptography;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using Microsoft.Win32;
using System.Security.AccessControl;
using System.Security.Principal;

namespace SnowRC.Setup {
internal sealed class Scope {
    internal string RegistryPath = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\SnowRC";
    internal string Desktop = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    internal string Programs = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Programs), "SnowRC");
}

internal static class InstallerCore {
    internal const string Marker=".snowrc-install";
    internal const string Identity="SnowRC-install-6188aee8-5a33-48b6-bba0-eb3921849165";
    internal static readonly string[] Owned={"SnowRC.exe","snowrc-cli.exe","Uninstall.exe",Marker};

    internal static string DefaultPath {
        get { return @"C:\SnowRC"; }
    }
    internal static string NormalizePath(string path) {
        if(String.IsNullOrWhiteSpace(path) || !Path.IsPathRooted(path) || path.StartsWith(@"\\",StringComparison.Ordinal)) throw new IOException("请选择本机磁盘上的独立安装文件夹。");
        string full=Path.GetFullPath(path).TrimEnd(Path.DirectorySeparatorChar);
        if(full.Length<4 || full.Length>200 || full.Equals(Path.GetPathRoot(full).TrimEnd('\\'),StringComparison.OrdinalIgnoreCase)) throw new IOException("不能安装到磁盘根目录或过长路径。");
        foreach(string reserved in new[]{Environment.GetFolderPath(Environment.SpecialFolder.Windows),Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory),Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments),Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86)}) {
            if(!String.IsNullOrEmpty(reserved) && (full.Equals(reserved.TrimEnd('\\'),StringComparison.OrdinalIgnoreCase) || (reserved==Environment.GetFolderPath(Environment.SpecialFolder.Windows) && full.StartsWith(reserved.TrimEnd('\\')+"\\",StringComparison.OrdinalIgnoreCase)))) throw new IOException("请选择独立程序目录，不要使用系统目录或个人文件夹本身。");
        }
        for(DirectoryInfo current=new DirectoryInfo(full);current!=null;current=current.Parent) {
            if(current.Exists && (current.Attributes&FileAttributes.ReparsePoint)!=0) throw new IOException("安装路径包含目录链接，请选择普通文件夹。");
        }
        return full;
    }
    internal static bool IsOwned(string folder) {
        string file=Path.Combine(folder,Marker);
        return File.Exists(file) && new FileInfo(file).Length<1024 && File.ReadLines(file).FirstOrDefault()==Identity;
    }
    internal static string Hash(Stream input) {using(SHA256 sha=SHA256.Create())return BitConverter.ToString(sha.ComputeHash(input)).Replace("-","").ToLowerInvariant();}
    internal static string HashFile(string file) {using(FileStream stream=File.OpenRead(file))return Hash(stream);}
    internal static Stream Resource(string name) {Stream stream=Assembly.GetExecutingAssembly().GetManifestResourceStream("SnowRC."+name);if(stream==null)throw new IOException("安装资源缺失。");return stream;}
    internal static void VerifyPayload() {
        using(Stream source=Resource("Cli"))if(Hash(source)!=BuildInfo.CliHash)throw new IOException("命令行程序校验失败。");
        using(Stream source=Resource("Payload"))using(GZipStream unzip=new GZipStream(source,CompressionMode.Decompress)) {
            if(Hash(unzip)!=BuildInfo.PayloadHash)throw new IOException("安装程序校验失败，请重新下载。");
        }
        using(Stream source=Resource("Uninstaller"))if(Hash(source)!=BuildInfo.UninstallerHash)throw new IOException("卸载程序校验失败。");
    }
    internal static void CheckDirectory(string folder) {
        NormalizePath(folder);
        if(Directory.Exists(folder) && Directory.EnumerateFileSystemEntries(folder).Any() && !IsOwned(folder))throw new IOException("所选目录非空且不是 SnowRC 安装目录，请选择新的独立文件夹。");
        if(Directory.Exists(folder))foreach(string name in Owned) {
            string file=Path.Combine(folder,name);
            if(Directory.Exists(file))throw new IOException("安装目录中存在同名文件夹。");
            if(File.Exists(file)) {
                if((File.GetAttributes(file)&FileAttributes.ReparsePoint)!=0)throw new IOException("程序文件包含链接，请选择其他目录。");
                try {using(FileStream stream=new FileStream(file,FileMode.Open,FileAccess.ReadWrite,FileShare.None)) {}}
                catch(IOException) {throw new IOException("程序仍在运行或文件被占用，请退出 SnowRC 后重试。");}
            }
        }
        if(new DriveInfo(Path.GetPathRoot(folder)).AvailableFreeSpace<BuildInfo.PayloadSize*3+8*1024*1024)throw new IOException("磁盘可用空间不足。");
    }

    private sealed class Value {internal object Data;internal RegistryValueKind Kind;}
    private static Dictionary<string,Value> Snapshot(string path) {
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(path)) {
            if(key==null)return null;
            return key.GetValueNames().ToDictionary(n=>n,n=>new Value{Data=key.GetValue(n,null,RegistryValueOptions.DoNotExpandEnvironmentNames),Kind=key.GetValueKind(n)});
        }
    }
    private static void Restore(string path,Dictionary<string,Value> snapshot) {
        if(snapshot==null){Registry.CurrentUser.DeleteSubKeyTree(path,false);return;}
        using(RegistryKey key=Registry.CurrentUser.CreateSubKey(path)) {
            foreach(string name in key.GetValueNames())if(!snapshot.ContainsKey(name))key.DeleteValue(name,false);
            foreach(var entry in snapshot)key.SetValue(entry.Key,entry.Value.Data,entry.Value.Kind);
        }
    }
    internal static void Shortcut(string file,string target) {
        Directory.CreateDirectory(Path.GetDirectoryName(file));
        object shell=null,link=null;
        try {
            shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell",true));
            link=shell.GetType().InvokeMember("CreateShortcut",BindingFlags.InvokeMethod,null,shell,new object[]{file});
            Type type=link.GetType();
            type.InvokeMember("TargetPath",BindingFlags.SetProperty,null,link,new object[]{target});
            type.InvokeMember("WorkingDirectory",BindingFlags.SetProperty,null,link,new object[]{Path.GetDirectoryName(target)});
            type.InvokeMember("Description",BindingFlags.SetProperty,null,link,new object[]{"SnowRC 远程协助"});
            type.InvokeMember("Save",BindingFlags.InvokeMethod,null,link,null);
        }finally{if(link!=null)Marshal.FinalReleaseComObject(link);if(shell!=null)Marshal.FinalReleaseComObject(shell);}
    }
    private static bool ShortcutTargets(string file,string target) {
        object shell=null,link=null;
        try {
            shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell",true));
            link=shell.GetType().InvokeMember("CreateShortcut",BindingFlags.InvokeMethod,null,shell,new object[]{file});
            string actual=link.GetType().InvokeMember("TargetPath",BindingFlags.GetProperty,null,link,null)as string;
            return !String.IsNullOrEmpty(actual)&&String.Equals(Path.GetFullPath(actual),Path.GetFullPath(target),StringComparison.OrdinalIgnoreCase);
        }finally{if(link!=null)Marshal.FinalReleaseComObject(link);if(shell!=null)Marshal.FinalReleaseComObject(shell);}
    }
    private static void StopBackground(string folder,bool disable,Scope scope) {
        // Installer self-tests use an isolated scope and never touch the user's host.
        if(scope.RegistryPath!=new Scope().RegistryPath || !IsOwned(folder))return;
        string app=Path.Combine(folder,"SnowRC.exe");
        string permission=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Snow_RC","unattended.dpapi");
        string startup=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Snow_RC","startup-service.json");
        if(!File.Exists(app)||(!File.Exists(permission)&&!File.Exists(startup)))return;
        if((File.GetAttributes(app)&FileAttributes.ReparsePoint)!=0)throw new IOException("程序文件包含链接。");
        using(var process=System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(app,disable?"--snowrc-disable-agent":"--snowrc-stop-agent"){UseShellExecute=false,CreateNoWindow=true})) {
            if(!process.WaitForExit(disable?120000:12000)||process.ExitCode!=0)throw new IOException("后台连接或服务尚未停止，请完成管理员授权后重试。");
        }
    }
    internal static void Install(string requested,bool desktop,Scope scope,Action<string,long,long> progress,Action beforeCommit=null) {
        string folder=NormalizePath(requested);StopBackground(folder,false,scope);CheckDirectory(folder);
        bool existed=Directory.Exists(folder);
        Directory.CreateDirectory(folder);
        {
            // The client remains user-writable for normal in-app updates. Other
            // local users must not be able to replace its executable or profile.
            DirectorySecurity security=new DirectorySecurity();
            SecurityIdentifier current=WindowsIdentity.GetCurrent().User;
            SecurityIdentifier system=new SecurityIdentifier(WellKnownSidType.LocalSystemSid,null);
            SecurityIdentifier administrators=new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid,null);
            SecurityIdentifier previous=Directory.GetAccessControl(folder,AccessControlSections.Owner).GetOwner(typeof(SecurityIdentifier))as SecurityIdentifier;
            if(previous==null||(!previous.Equals(current)&&!previous.Equals(system)&&!previous.Equals(administrators)))throw new IOException("所选目录属于其他用户，请选择自己的独立安装目录。");
            security.SetAccessRuleProtection(true,false);
            foreach(SecurityIdentifier sid in new[]{current,system,administrators}) {
                security.AddAccessRule(new FileSystemAccessRule(sid,FileSystemRights.FullControl,InheritanceFlags.ContainerInherit|InheritanceFlags.ObjectInherit,PropagationFlags.None,AccessControlType.Allow));
            }
            Directory.SetAccessControl(folder,security);
        }
        string stage=Path.Combine(folder,".snowrc-stage-"+Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(stage);
        var backups=new List<string>();var installed=new List<string>();
        var links=new Dictionary<string,byte[]>();
        Dictionary<string,Value> registry=Snapshot(scope.RegistryPath);
        bool registrationTouched=false,preserveStage=false;
        string desktopLink=Path.Combine(scope.Desktop,"SnowRC.lnk"),menuLink=Path.Combine(scope.Programs,"SnowRC.lnk");
        try {
            progress("正在写入程序文件…",0,BuildInfo.PayloadSize);
            using(Stream source=Resource("Payload"))using(GZipStream unzip=new GZipStream(source,CompressionMode.Decompress))using(FileStream output=File.Create(Path.Combine(stage,"SnowRC.exe"))) {
                byte[] buffer=new byte[65536];long total=0;int count;
                while((count=unzip.Read(buffer,0,buffer.Length))>0){total+=count;if(total>BuildInfo.PayloadSize)throw new IOException("安装文件大小无效。");output.Write(buffer,0,count);progress("正在写入程序文件…",total,BuildInfo.PayloadSize);}
                if(total!=BuildInfo.PayloadSize)throw new IOException("安装文件不完整。");
            }
            progress("正在校验程序文件…",0,0);
            using(Stream input=Resource("Cli"))using(FileStream output=File.Create(Path.Combine(stage,"snowrc-cli.exe")))input.CopyTo(output);
            if(HashFile(Path.Combine(stage,"snowrc-cli.exe"))!=BuildInfo.CliHash)throw new IOException("命令行程序校验失败。");
            if(HashFile(Path.Combine(stage,"SnowRC.exe"))!=BuildInfo.PayloadHash)throw new IOException("程序 SHA256 校验失败，原程序未替换。");
            using(Stream input=Resource("Uninstaller"))using(FileStream output=File.Create(Path.Combine(stage,"Uninstall.exe")))input.CopyTo(output);
            if(HashFile(Path.Combine(stage,"Uninstall.exe"))!=BuildInfo.UninstallerHash)throw new IOException("卸载程序校验失败。");
            File.WriteAllText(Path.Combine(stage,Marker),Identity+"\n"+BuildInfo.Version+"\n");
            progress("正在安装 SnowRC…",0,0);
            foreach(string name in Owned) {
                string target=Path.Combine(folder,name);
                if(File.Exists(target)){File.Move(target,Path.Combine(stage,name+".backup"));backups.Add(name);}
                File.Move(Path.Combine(stage,name),target);installed.Add(name);
            }
            progress("正在创建快捷方式…",0,0);
            foreach(string file in new[]{menuLink,desktopLink})links[file]=File.Exists(file)?File.ReadAllBytes(file):null;
            Shortcut(menuLink,Path.Combine(folder,"SnowRC.exe"));
            if(desktop)Shortcut(desktopLink,Path.Combine(folder,"SnowRC.exe"));
            progress("正在登记卸载信息…",0,0);registrationTouched=true;
            using(RegistryKey key=Registry.CurrentUser.CreateSubKey(scope.RegistryPath)) {
                key.SetValue("DisplayName","SnowRC");key.SetValue("DisplayVersion",BuildInfo.Version);key.SetValue("Publisher","SnowRC");
                key.SetValue("InstallLocation",folder);key.SetValue("DisplayIcon",Path.Combine(folder,"SnowRC.exe"));
                key.SetValue("UninstallString","\""+Path.Combine(folder,"Uninstall.exe")+"\"");
                key.SetValue("NoModify",1,RegistryValueKind.DWord);key.SetValue("NoRepair",1,RegistryValueKind.DWord);
                key.SetValue("EstimatedSize",(int)(BuildInfo.PayloadSize/1024+100),RegistryValueKind.DWord);
            }
            if(beforeCommit!=null)beforeCommit();
            progress("安装完成",BuildInfo.PayloadSize,BuildInfo.PayloadSize);
        }catch {
            try {
            foreach(var entry in links) {if(entry.Value==null){if(File.Exists(entry.Key))File.Delete(entry.Key);}else File.WriteAllBytes(entry.Key,entry.Value);}
            if(registrationTouched)Restore(scope.RegistryPath,registry);
            foreach(string name in installed){string file=Path.Combine(folder,name);if(File.Exists(file))File.Delete(file);}
            foreach(string name in backups){string backup=Path.Combine(stage,name+".backup");if(File.Exists(backup))File.Move(backup,Path.Combine(folder,name));}
            }catch(Exception rollback){preserveStage=true;throw new IOException("恢复失败，原文件备份保留在："+stage,rollback);}
            throw;
        }finally {
            if(!preserveStage){
            // Only known files in this newly-created staging directory are removed.
            foreach(string name in Owned)foreach(string suffix in new[]{"",".backup"}) {string file=Path.Combine(stage,name+suffix);if(File.Exists(file))File.Delete(file);}
            if(!Directory.EnumerateFileSystemEntries(stage).Any())Directory.Delete(stage);
            if(!existed&&!Directory.EnumerateFileSystemEntries(folder).Any())Directory.Delete(folder);
            }
        }
    }

    internal static void Uninstall(string requested,Scope scope) {
        string folder=NormalizePath(requested);
        if(!IsOwned(folder))throw new IOException("未找到有效的 SnowRC 安装标记，未删除任何文件。");
        StopBackground(folder,true,scope);
        foreach(string name in Owned){string file=Path.Combine(folder,name);if(File.Exists(file)){if((File.GetAttributes(file)&FileAttributes.ReparsePoint)!=0)throw new IOException("程序目录包含链接。");using(FileStream stream=new FileStream(file,FileMode.Open,FileAccess.ReadWrite,FileShare.None)) {}}}
        foreach(string name in Owned){string file=Path.Combine(folder,name);if(File.Exists(file))File.Delete(file);}
        foreach(string file in new[]{Path.Combine(scope.Desktop,"SnowRC.lnk"),Path.Combine(scope.Programs,"SnowRC.lnk")})if(File.Exists(file)) {
            // Only remove shortcuts when the registered install is this directory.
            using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath))if(key!=null&&String.Equals(key.GetValue("InstallLocation")as string,folder,StringComparison.OrdinalIgnoreCase)&&ShortcutTargets(file,Path.Combine(folder,"SnowRC.exe")))File.Delete(file);
        }
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath)) {
            if(key!=null&&String.Equals(key.GetValue("InstallLocation")as string,folder,StringComparison.OrdinalIgnoreCase)){key.Close();Registry.CurrentUser.DeleteSubKeyTree(scope.RegistryPath,false);}
        }
        if(Directory.Exists(scope.Programs)&&!Directory.EnumerateFileSystemEntries(scope.Programs).Any())Directory.Delete(scope.Programs);
        if(!Directory.EnumerateFileSystemEntries(folder).Any())Directory.Delete(folder);
    }
}
}
