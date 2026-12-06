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
using System.Diagnostics;
using System.Text;

namespace SnowRC.Setup {
internal sealed class Scope {
    internal int CloseTimeoutMilliseconds = 8000;
    internal string RegistryPath = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\SnowRC";
    internal string Desktop = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    internal string Programs = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Programs), "SnowRC");
}

internal static class InstallerCore {
    internal const string Marker=".snowrc-install";
    internal const string Identity="SnowRC-install-6188aee8-5a33-48b6-bba0-eb3921849165";
    internal static readonly string[] Owned={"SnowRC.exe","snowrc-cli.exe","Uninstall.exe",Marker};

    // Machine identity: one per PC, shared by every reinstall and Windows user.
    // Created by the elevated client step, never by the uninstaller's keep path.
    internal static string IdentityFolder {
        get { return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData),"SnowRC","Identity"); }
    }
    internal static string IdentityFile {
        get { return Path.Combine(IdentityFolder,"identity.json"); }
    }
    internal static bool IdentityPresent() {
        try { return File.Exists(IdentityFile); }
        catch(IOException) { return false; }
        catch(UnauthorizedAccessException) { return true; }
    }
    // Only the file (and now-empty owned directories) are removed. ProgramData
    // itself and anything else SnowRC stored stay untouched.
    internal static void PurgeIdentity() {
        string file=IdentityFile;
        if(File.Exists(file)) {
            if((File.GetAttributes(file)&FileAttributes.ReparsePoint)!=0)throw new IOException("设备身份文件是链接，未删除。");
            File.Delete(file);
        }
        foreach(string folder in new[]{IdentityFolder,Path.GetDirectoryName(IdentityFolder)}) {
            if(Directory.Exists(folder)&&!Directory.EnumerateFileSystemEntries(folder).Any())Directory.Delete(folder);
        }
    }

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
    internal static void CheckDirectory(string folder,bool checkLocks=true,bool checkSpace=true) {
        NormalizePath(folder);
        if(Directory.Exists(folder) && Directory.EnumerateFileSystemEntries(folder).Any() && !IsOwned(folder))throw new IOException("所选目录非空且不是 SnowRC 安装目录，请选择新的独立文件夹。");
        if(Directory.Exists(folder))foreach(string name in Owned) {
            string file=Path.Combine(folder,name);
            if(Directory.Exists(file))throw new IOException("安装目录中存在同名文件夹。");
            if(File.Exists(file)) {
                if((File.GetAttributes(file)&FileAttributes.ReparsePoint)!=0)throw new IOException("程序文件包含链接，请选择其他目录。");
                if(checkLocks)try {using(FileStream stream=new FileStream(file,FileMode.Open,FileAccess.ReadWrite,FileShare.None)) {}}
                catch(IOException) {throw new IOException("SnowRC 已尝试自动关闭，但程序文件仍被占用。请关闭其他占用该文件的程序后重试；配置未删除。");}
            }
        }
        if(checkSpace&&new DriveInfo(Path.GetPathRoot(folder)).AvailableFreeSpace<BuildInfo.PayloadSize*3+8*1024*1024)throw new IOException("磁盘可用空间不足。");
    }

    internal static string PreviousInstall(Scope scope) {
        using(RegistryKey key=Registry.CurrentUser.OpenSubKey(scope.RegistryPath)) {
            string path=key==null?null:key.GetValue("InstallLocation")as string;
            if(String.IsNullOrEmpty(path))return null;
            try {path=NormalizePath(path);return IsOwned(path)?path:null;}
            catch(IOException){return null;}
        }
    }
    private static class Native {
        [DllImport("kernel32.dll",SetLastError=true)]internal static extern IntPtr OpenProcess(uint access,bool inherit,int pid);
        [DllImport("kernel32.dll")]internal static extern bool CloseHandle(IntPtr handle);
        [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)]internal static extern bool QueryFullProcessImageName(IntPtr process,int flags,StringBuilder path,ref int length);
        [DllImport("kernel32.dll")]internal static extern uint WaitForSingleObject(IntPtr process,uint timeout);
        [DllImport("kernel32.dll",SetLastError=true)]internal static extern bool TerminateProcess(IntPtr process,uint code);
        [DllImport("advapi32.dll",SetLastError=true)]internal static extern bool OpenProcessToken(IntPtr process,uint access,out IntPtr token);
    }
    private static bool SameProcess(IntPtr handle,Process process,string target) {
        if(Native.WaitForSingleObject(handle,0)==0)return false;
        StringBuilder buffer=new StringBuilder(32768);int length=buffer.Capacity;
        if(!Native.QueryFullProcessImageName(handle,0,buffer,ref length)||!String.Equals(Path.GetFullPath(buffer.ToString()),target,StringComparison.OrdinalIgnoreCase))return false;
        try {if(process.SessionId!=Process.GetCurrentProcess().SessionId)return false;}
        catch(InvalidOperationException){return false;}
        IntPtr token;
        if(!Native.OpenProcessToken(handle,8,out token))return false;
        try {using(WindowsIdentity identity=new WindowsIdentity(token))return identity.User.Equals(WindowsIdentity.GetCurrent().User);}
        finally {Native.CloseHandle(token);}
    }
    internal static void CloseApplications(string folder,Scope scope) {
        folder=NormalizePath(folder);
        if(!IsOwned(folder))return;
        // Only handles whose executable path, owner and interactive session all
        // match are eligible. Never kill by image name alone or touch SCM workers.
        foreach(string file in new[]{"SnowRC.exe","snowrc-cli.exe"}) {
            string target=Path.Combine(folder,file);
            foreach(Process process in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(file)))using(process) {
                if(process.Id==Process.GetCurrentProcess().Id)continue;
                IntPtr handle=Native.OpenProcess(0x00101000,false,process.Id);
                if(handle==IntPtr.Zero)continue;
                try {
                    if(!SameProcess(handle,process,target))continue;
                    if(file=="SnowRC.exe"&&scope.RegistryPath==new Scope().RegistryPath) {
                        // New clients exit through the same user-confirmed GUI
                        // lifecycle, preserving recording and settings state.
                        using(Process quit=Process.Start(new ProcessStartInfo(target,"control quit"){UseShellExecute=false,CreateNoWindow=true})) {
                            if(quit!=null&&!quit.WaitForExit(2500))quit.Kill();
                        }
                        if(Native.WaitForSingleObject(handle,0)==0)continue;
                    }
                    try {process.CloseMainWindow();}catch(InvalidOperationException){}
                    if(Native.WaitForSingleObject(handle,(uint)scope.CloseTimeoutMilliseconds)==0)continue;
                    IntPtr terminable=Native.OpenProcess(0x00101001,false,process.Id);
                    if(terminable==IntPtr.Zero)throw new IOException("无法自动关闭旧版 SnowRC，请先退出旧程序或使用同一账号的管理员权限重试。");
                    try {
                        if(!SameProcess(terminable,process,target))throw new IOException("旧程序身份已变化，已停止升级。");
                        if(!Native.TerminateProcess(terminable,0)||Native.WaitForSingleObject(terminable,5000)!=0)throw new IOException("旧版 SnowRC 尚未退出，旧程序与配置已保留。");
                    }finally{Native.CloseHandle(terminable);}
                }finally{Native.CloseHandle(handle);}
            }
        }
    }
    internal static void CleanupPrevious(string previous,string installed) {
        if(String.IsNullOrEmpty(previous))return;
        previous=NormalizePath(previous);installed=NormalizePath(installed);
        if(String.Equals(previous,installed,StringComparison.OrdinalIgnoreCase)||!IsOwned(previous)||!IsOwned(installed))return;
        // Only this installer's enumerated program files; keep all config, logs,
        // recordings, unknown files and the directory itself. No recursive delete.
        foreach(string name in Owned) {
            string file=Path.Combine(previous,name);
            if(File.Exists(file)) {
                if((File.GetAttributes(file)&FileAttributes.ReparsePoint)!=0)throw new IOException("旧目录包含链接，未清理旧程序文件。");
                File.Delete(file);
            }
        }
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
        string folder=NormalizePath(requested);
        CheckDirectory(folder,false);
        string previous=PreviousInstall(scope);
        if(previous!=null&&!String.Equals(previous,folder,StringComparison.OrdinalIgnoreCase)) {
            CheckDirectory(previous,false,false);
            progress("正在关闭旧版 SnowRC…",0,0);
            StopBackground(previous,false,scope);CloseApplications(previous,scope);
        }
        progress("正在关闭 SnowRC 并准备升级…",0,0);
        StopBackground(folder,false,scope);CloseApplications(folder,scope);CheckDirectory(folder);
        bool existed=Directory.Exists(folder);
        Directory.CreateDirectory(folder);
        {
            // The client remains user-writable for normal in-app updates. Other
            // local users must not be able to replace its executable or profile.
            DirectorySecurity security=new DirectorySecurity();
            SecurityIdentifier current=WindowsIdentity.GetCurrent().User;
            SecurityIdentifier system=new SecurityIdentifier(WellKnownSidType.LocalSystemSid,null);
            SecurityIdentifier administrators=new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid,null);
            SecurityIdentifier previousOwner=Directory.GetAccessControl(folder,AccessControlSections.Owner).GetOwner(typeof(SecurityIdentifier))as SecurityIdentifier;
            if(previousOwner==null||(!previousOwner.Equals(current)&&!previousOwner.Equals(system)&&!previousOwner.Equals(administrators)))throw new IOException("所选目录属于其他用户，请选择自己的独立安装目录。");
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
