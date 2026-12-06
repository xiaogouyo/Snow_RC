using System;
using System.IO;
using System.Diagnostics;
using System.Reflection;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Markup;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Forms=System.Windows.Forms;

namespace SnowRC.Setup {
internal static class Program {
    [STAThread] private static int Main(string[] args) {
        try {
            if(args.Length==1&&args[0]=="--verify-payload"){InstallerCore.VerifyPayload();return 0;}
            if(args.Length==2&&args[0]=="--integration-test"){InstallerTests.Run(args[1]);return 0;}
            if(args.Length==3&&args[0]=="--render-preview") {
                SetupWindow preview=new SetupWindow(true);preview.Render(args[1],args[2]);return 0;
            }
            using(Mutex mutex=new Mutex(false,@"Local\SnowRC-Setup-CurrentUser")) {
                bool acquired=false;
                try {
                    try{acquired=mutex.WaitOne(0);}catch(AbandonedMutexException){acquired=true;}
                    if(!acquired)return 21;
                    return new Application().Run(new SetupWindow(false).Window);
                }finally{if(acquired)mutex.ReleaseMutex();}
            }
        }catch(Exception error){
            if(args.Length>0){Console.Error.WriteLine(error);return 1;}
            MessageBox.Show(error.Message,"SnowRC 安装",MessageBoxButton.OK,MessageBoxImage.Error);return 1;
        }
    }
}

internal sealed class SetupWindow {
    internal readonly Window Window;
    private readonly Canvas design;
    private readonly TextBox path;
    private readonly Button action,browse;
    private readonly TextBlock actionText,status,title,detail;
    private readonly Grid ready;
    private readonly StackPanel progressPanel;
    private readonly ProgressBar progress;
    private readonly CheckBox launch,desktop;
    private bool busy,complete,upgrading;
    private string installed;
    private readonly bool preview;
    private static BitmapImage LoadImage(string resource) {
        using(Stream stream=InstallerCore.Resource(resource)) {
            BitmapImage bitmap=new BitmapImage();bitmap.BeginInit();bitmap.CacheOption=BitmapCacheOption.OnLoad;bitmap.StreamSource=stream;bitmap.EndInit();bitmap.Freeze();
            return bitmap;
        }
    }
    internal SetupWindow(bool preview) {
        this.preview=preview;
        using(Stream stream=InstallerCore.Resource("Layout"))Window=(Window)XamlReader.Load(stream);
        design=(Canvas)Window.FindName("Design");
        ((Image)Window.FindName("Character")).Source=LoadImage("Character");
        Window.Icon=LoadImage("Logo");
        ((Image)Window.FindName("Logo")).Source=Window.Icon;
        path=(TextBox)Window.FindName("InstallPath");path.Text=InstallerCore.DefaultPath;
        using(Microsoft.Win32.RegistryKey key=Microsoft.Win32.Registry.CurrentUser.OpenSubKey(new Scope().RegistryPath)) {
            string previous=key==null?null:key.GetValue("InstallLocation")as string;
            if(!String.IsNullOrEmpty(previous)&&InstallerCore.IsOwned(previous))path.Text=previous;
        }
        action=(Button)Window.FindName("Install");browse=(Button)Window.FindName("Browse");
        actionText=(TextBlock)Window.FindName("ActionText");status=(TextBlock)Window.FindName("Status");
        title=(TextBlock)Window.FindName("ProgressTitle");detail=(TextBlock)Window.FindName("ProgressDetail");
        ready=(Grid)Window.FindName("ReadyPanel");progressPanel=(StackPanel)Window.FindName("ProgressPanel");progress=(ProgressBar)Window.FindName("Progress");
        launch=(CheckBox)Window.FindName("LaunchAfter");desktop=(CheckBox)Window.FindName("DesktopShortcut");
        ((TextBlock)Window.FindName("Version")).Text="v"+BuildInfo.Version+" · Windows x64";
        ((Button)Window.FindName("Minimize")).Click+=delegate{Window.WindowState=WindowState.Minimized;};
        ((Button)Window.FindName("Close")).Click+=delegate{if(!busy)Window.Close();};
        Window.Closing+=delegate(object sender,System.ComponentModel.CancelEventArgs e){if(busy){e.Cancel=true;status.Text="正在安装，请等待当前步骤完成。";}};
        Window.MouseLeftButtonDown+=delegate(object sender,MouseButtonEventArgs e){if(e.OriginalSource is System.Windows.Shapes.Path||e.OriginalSource is Image||e.OriginalSource is Canvas){try{Window.DragMove();}catch(InvalidOperationException){}}};
        browse.Click+=delegate {
            using(Forms.FolderBrowserDialog picker=new Forms.FolderBrowserDialog()) {
                picker.Description="选择 SnowRC 安装文件夹";picker.SelectedPath=path.Text;
                if(picker.ShowDialog()==Forms.DialogResult.OK)path.Text=picker.SelectedPath;
            }
        };
        action.Click+=async delegate{if(complete)Finish();else await Install();};
        ((Button)Window.FindName("CameraPrivacy")).Click+=delegate{OpenPrivacy("ms-settings:privacy-webcam");};
        ((Button)Window.FindName("MicPrivacy")).Click+=delegate{OpenPrivacy("ms-settings:privacy-microphone");};
        Window.Loaded+=delegate {
            double scale=Math.Min(1,Math.Min(SystemParameters.WorkArea.Width/1020.0,SystemParameters.WorkArea.Height/690.0));
            Window.Width=1000*scale;Window.Height=660*scale;
            Window.Left=SystemParameters.WorkArea.Left+(SystemParameters.WorkArea.Width-Window.Width)/2;
            Window.Top=SystemParameters.WorkArea.Top+(SystemParameters.WorkArea.Height-Window.Height)/2;
            if(SystemParameters.ClientAreaAnimation&&!preview){Window.Opacity=0;Window.BeginAnimation(UIElement.OpacityProperty,new System.Windows.Media.Animation.DoubleAnimation(0,1,TimeSpan.FromMilliseconds(180)));}
        };
    }
    private void SetBusy() {
        busy=true;ready.Visibility=Visibility.Collapsed;progressPanel.Visibility=Visibility.Visible;progress.IsIndeterminate=true;
        action.IsEnabled=false;browse.IsEnabled=false;path.IsEnabled=false;desktop.IsEnabled=false;launch.IsEnabled=false;
        actionText.Text="正在安装…";title.Text="正在安装 SnowRC";status.Text="安装期间需要一次管理员授权，以注册远控后台服务。";
    }
    private void SetComplete() {
        busy=false;complete=true;ready.Visibility=Visibility.Collapsed;progressPanel.Visibility=Visibility.Visible;
        title.Text=upgrading?"升级完成":"安装完成";detail.Text=upgrading?"旧版程序已替换，账号与配置已保留。":"已完成文件校验、快捷方式登记与后台服务初始化。";progress.IsIndeterminate=false;progress.Value=100;
        action.IsEnabled=true;actionText.Text="完成安装";launch.IsEnabled=true;
        ((StackPanel)Window.FindName("PrivacyLinks")).Visibility=Visibility.Visible;
        status.Text="无人值守设备请在 SnowRC 设置中授权。";
        ((System.Windows.Shapes.Path)Window.FindName("DownloadIcon")).Data=Geometry.Parse("M 0,12 L 8,20 L 23,1");
    }
    private void OpenPrivacy(string uri) {
        try {Process.Start(new ProcessStartInfo(uri){UseShellExecute=true});}
        catch(System.ComponentModel.Win32Exception) {status.Text="请在 Windows 设置 → 隐私中检查桌面应用访问权限。";}
    }
    private async Task Install() {
        if(busy)return;
        try {
            installed=InstallerCore.NormalizePath(path.Text);
            Scope scope=new Scope();
            string previous=InstallerCore.PreviousInstall(scope);
            upgrading=previous!=null||InstallerCore.IsOwned(installed);
            if(upgrading&&MessageBox.Show(Window,
                "检测到已安装的 SnowRC，准备升级至 v"+BuildInfo.Version+"。\n\n安装器将自动关闭主程序和远控连接，替换旧版程序文件，保留账号、配置、设备授权、日志和录像。\n\n请先保存未完成的操作；旧程序无法正常退出时将自动结束进程。是否继续？",
                "升级 SnowRC",MessageBoxButton.YesNo,MessageBoxImage.Information,MessageBoxResult.No)!=MessageBoxResult.Yes)return;
            bool makeDesktop=desktop.IsChecked==true;SetBusy();
            await Task.Run(delegate {
                InstallerCore.Install(installed,makeDesktop,scope,delegate(string stage,long written,long total) {
                    Window.Dispatcher.Invoke(new Action(delegate {
                        detail.Text=stage;progress.IsIndeterminate=total==0;
                        if(total>0){progress.Value=written*100.0/total;detail.Text=stage+String.Format(" {0:0.0} / {1:0.0} MB",written/1048576.0,total/1048576.0);}
                    }));
                });
                Window.Dispatcher.Invoke(new Action(delegate { detail.Text="正在注册远控后台服务，请允许管理员授权…";progress.IsIndeterminate=true; }));
                // Capture the actual installing user's SID before UAC. The
                // elevated helper must not infer an alternate admin's identity.
                string sid=System.Security.Principal.WindowsIdentity.GetCurrent().User.Value;
                using(Process service=Process.Start(new ProcessStartInfo(Path.Combine(installed,"SnowRC.exe"),
                    "--snowrc-service-setup install "+sid) {UseShellExecute=true,Verb="runas",WindowStyle=ProcessWindowStyle.Hidden,WorkingDirectory=installed})) {
                    if(service==null)throw new IOException("无法启动后台服务初始化，程序文件已安装，请重试完成服务注册。");
                    service.WaitForExit();
                    if(service.ExitCode!=0)throw new IOException("程序文件已安装，但后台服务初始化失败，请重试安装或在设置中修复服务。");
                }
                if(previous!=null&&!String.Equals(previous,installed,StringComparison.OrdinalIgnoreCase)) {
                    using(Process migrate=Process.Start(new ProcessStartInfo(Path.Combine(installed,"SnowRC.exe"),
                        "--snowrc-migrate-install \""+previous+"\""){UseShellExecute=false,CreateNoWindow=true,WorkingDirectory=installed})) {
                        if(migrate==null||!migrate.WaitForExit(15000)||migrate.ExitCode!=0)throw new IOException("新版已安装，但配置路径迁移未完成，旧版程序已保留，请重试。");
                    }
                    InstallerCore.CleanupPrevious(previous,installed);
                }
            });
            SetComplete();
        }catch(Exception error) {
            busy=false;complete=false;ready.Visibility=Visibility.Visible;progressPanel.Visibility=Visibility.Collapsed;
            action.IsEnabled=true;actionText.Text="重试安装";browse.IsEnabled=true;path.IsEnabled=true;desktop.IsEnabled=true;launch.IsEnabled=true;
            status.Text=error.Message;
        }
    }
    private void Finish() {
        if(launch.IsChecked==true) {
            try {Process.Start(new ProcessStartInfo(Path.Combine(installed,"SnowRC.exe")){UseShellExecute=true,WorkingDirectory=installed});}
            catch(Exception){status.Text="已安装，可从桌面或开始菜单打开 SnowRC。";return;}
        }
        Window.Close();
    }
    internal void Render(string destination,string state) {
        path.Text=@"D:\Apps\SnowRC";
        if(state=="progress"){SetBusy();progress.IsIndeterminate=false;progress.Value=58;detail.Text="正在写入程序文件… 11.1 / 19.2 MB";}
        else if(state=="complete")SetComplete();
        design.Measure(new Size(1000,660));design.Arrange(new Rect(0,0,1000,660));design.UpdateLayout();
        RenderTargetBitmap bitmap=new RenderTargetBitmap(1500,990,144,144,PixelFormats.Pbgra32);bitmap.Render(design);
        PngBitmapEncoder encoder=new PngBitmapEncoder();encoder.Frames.Add(BitmapFrame.Create(bitmap));
        using(FileStream stream=File.Create(destination))encoder.Save(stream);
    }
}
}
