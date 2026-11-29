using System;
using System.IO;
using System.Diagnostics;
using System.Reflection;
using System.Windows.Forms;

namespace SnowRC.Setup {
internal static class Uninstaller {
    private static string Quote(string value){return "\""+value.TrimEnd('\\').Replace("\"","")+"\"";}
    [STAThread] private static int Main(string[] args){
        try {
            if(args.Length==4&&args[0]=="--remove"&&args[2]=="--wait-pid") {
                int processId;if(!Int32.TryParse(args[3],out processId))throw new IOException("卸载参数无效。");
                try{using(Process parent=Process.GetProcessById(processId))if(!parent.WaitForExit(10000))throw new IOException("原卸载程序尚未退出，请重试。");}catch(ArgumentException){}
                string target=InstallerCore.NormalizePath(args[1]);
                InstallerCore.Uninstall(target,new Scope());
                MessageBox.Show("SnowRC 已卸载。本机账号与偏好设置已保留。","SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Information);return 0;
            }
            if(args.Length!=0)return 2;
            string folder=Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
            if(!InstallerCore.IsOwned(folder))throw new IOException("未找到 SnowRC 安装标记。");
            if(MessageBox.Show("确定卸载 SnowRC？本机账号与偏好设置将保留。","卸载 SnowRC",MessageBoxButtons.YesNo,MessageBoxIcon.Question)!=DialogResult.Yes)return 0;
            string helper=Path.Combine(Path.GetTempPath(),"SnowRC-uninstall-"+Guid.NewGuid().ToString("N")+".exe");
            File.Copy(Assembly.GetExecutingAssembly().Location,helper);
            Process.Start(new ProcessStartInfo(helper,"--remove "+Quote(folder)+" --wait-pid "+Process.GetCurrentProcess().Id){UseShellExecute=false});
            return 0;
        }catch(Exception error){MessageBox.Show(error.Message,"无法卸载 SnowRC",MessageBoxButtons.OK,MessageBoxIcon.Error);return 1;}
    }
}
}
