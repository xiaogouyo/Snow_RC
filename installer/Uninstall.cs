using System;
using System.IO;
using System.Diagnostics;
using System.Reflection;
using System.Windows.Forms;

namespace SnowRC.Setup {
internal static class Uninstaller {
    private static string Quote(string value){return "\""+value.TrimEnd('\\').Replace("\"","")+"\"";}
    // 0 = revoked, 4 = could not revoke right now (offline / not signed in)
    private static int RevokeDevice(string folder,out string detail){
        detail=String.Empty;
        string app=Path.Combine(folder,"SnowRC.exe");
        if(!File.Exists(app))return 4;
        try {
            using(Process revoke=Process.Start(new ProcessStartInfo(app,"--snowrc-revoke-device"){
                UseShellExecute=false,CreateNoWindow=true,RedirectStandardError=true,RedirectStandardOutput=true
            })) {
                string error=revoke.StandardError.ReadToEnd();
                revoke.StandardOutput.ReadToEnd();
                if(!revoke.WaitForExit(40000))return 4;
                detail=error.Trim();
                return revoke.ExitCode;
            }
        }catch(Exception error){
            detail=error.Message;
            return 4;
        }
    }
    private static void StartHelper(string helper,string folder,bool purge,bool elevated){
        ProcessStartInfo info=new ProcessStartInfo(helper,
            "--remove "+Quote(folder)+" --wait-pid "+Process.GetCurrentProcess().Id+(purge?" --purge":String.Empty)) {
            UseShellExecute=true,
            WindowStyle=ProcessWindowStyle.Hidden
        };
        // Deleting the machine identity needs ProgramData write access.
        if(elevated)info.Verb="runas";
        try {Process.Start(info);}
        catch(System.ComponentModel.Win32Exception) {
            MessageBox.Show(purge
                ?"已取消管理员授权，本机数据与设备身份未删除。"
                :"已取消管理员授权，卸载未开始。","SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Information);
        }
    }
    [STAThread] private static int Main(string[] args){
        try {
            if(args.Length>=4&&args[0]=="--remove"&&args[2]=="--wait-pid") {
                bool purge=Array.IndexOf(args,"--purge")>=0;
                int processId;if(!Int32.TryParse(args[3],out processId))throw new IOException("卸载参数无效。");
                try{using(Process parent=Process.GetProcessById(processId))if(!parent.WaitForExit(10000))throw new IOException("原卸载程序尚未退出，请重试。");}catch(ArgumentException){}
                string target=InstallerCore.NormalizePath(args[1]);
                InstallerCore.Uninstall(target,new Scope());
                if(purge)InstallerCore.PurgeIdentity();
                MessageBox.Show(purge
                    ?"SnowRC 已卸载。本机设备身份与远程访问授权已删除，SnowRC 账号保留；重新安装会生成新的设备 ID。"
                    :"SnowRC 已卸载。本机账号与偏好设置已保留，重装后可继续使用原设备与授权。",
                    "SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Information);
                return 0;
            }
            if(args.Length!=0)return 2;
            string folder=Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
            if(!InstallerCore.IsOwned(folder))throw new IOException("未找到 SnowRC 安装标记。");
            DialogResult choice=MessageBox.Show(
                "确定卸载 SnowRC？\n\n"+
                "『是』  卸载并保留配置（默认）：保留本机账号、设备身份与访问授权，重装后继续使用同一设备。\n"+
                "『否』  卸载并注销此设备：删除本机账号数据、设备身份与远程访问授权，不删除 SnowRC 账号；需要重新登录与授权。\n"+
                "『取消』 不做任何修改。\n\n"+
                "升级与覆盖安装不会注销设备。",
                "卸载 SnowRC",MessageBoxButtons.YesNoCancel,MessageBoxIcon.Question,MessageBoxDefaultButton.Button1);
            if(choice==DialogResult.Cancel)return 0;
            bool erase=choice==DialogResult.No;
            string helper=Path.Combine(Path.GetTempPath(),"SnowRC-uninstall-"+Guid.NewGuid().ToString("N")+".exe");
            File.Copy(Assembly.GetExecutingAssembly().Location,helper);
            if(!erase) {
                MessageBox.Show(
                    "SnowRC 将卸载，本机账号、设备身份与访问授权保留。\n\n若要把这台电脑从账号里彻底移除，请重新运行卸载并选择『否』，或在其它的同账号设备上注销此设备。",
                    "卸载 SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Information);
                StartHelper(helper,folder,false,false);
                return 0;
            }
            string detail;
            int revoke=RevokeDevice(folder,out detail);
            if(revoke!=0) {
                DialogResult proceed=MessageBox.Show(
                    "无法在线注销此设备（可能处于离线状态或本机未登录）。\n"+
                    (String.IsNullOrEmpty(detail)?String.Empty:"\n"+detail+"\n")+
                    "\n继续只会删除本机数据；设备记录会保留到凭据过期。\n"+
                    "请在其它同账号设备的「我的设备 → 设备详情 → 注销此设备」中立即移除它。\n\n是否继续删除本机数据？",
                    "离线注销",MessageBoxButtons.YesNo,MessageBoxIcon.Warning,MessageBoxDefaultButton.Button2);
                if(proceed!=DialogResult.Yes)return 0;
            }
            StartHelper(helper,folder,true,true);
            return 0;
        }catch(Exception error){MessageBox.Show(error.Message,"无法卸载 SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Error);return 1;}
    }
}
}
