using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("MiConnectLite 多设备测试包")]
[assembly: AssemblyProduct("MiConnectLite")]
[assembly: AssemblyVersion("0.2.1.1")]

internal static class TestPack {
    const string Title = "MiConnectLite 多设备测试版";
    const string Verb = @"Software\Classes\AllFilesystemObjects\shell\MiConnectLite.SendToPhone";
    const string FolderName = "MiConnectLite 多设备版";
    static readonly string Folder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory), FolderName);
    static readonly string Exe = Path.Combine(Folder,"MiConnectLite.exe");
    [DllImport("shell32.dll")] static extern void SHChangeNotify(int id, uint flags, IntPtr a, IntPtr b);
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();

    static string Hash(Stream stream) {
        using (var h=SHA256.Create()) return Convert.ToBase64String(h.ComputeHash(stream));
    }
    static void Extract(string dest) {
        Directory.CreateDirectory(dest);
        if ((File.GetAttributes(dest) & FileAttributes.ReparsePoint)!=0) throw new IOException("请使用普通文件夹。");
        using(var stream=Assembly.GetExecutingAssembly().GetManifestResourceStream("Payload.zip"))
        using(var archive=new ZipArchive(stream,ZipArchiveMode.Read)) {
            foreach(var e in archive.Entries) {
                if(e.Name!=e.FullName || e.Name=="" || e.Name.Contains(":")) throw new IOException("文件列表无效。");
                string path=Path.Combine(dest,e.Name);
                if(!File.Exists(path)) continue;
                using(var old=File.OpenRead(path))
                using(var src=e.Open()) if(Hash(old)!=Hash(src)) throw new IOException("发现同名的其他版本，已保留原文件。请先备份并移走桌面的「"+FolderName+"」文件夹。\n"+e.Name);
            }
            foreach(var e in archive.Entries) {
                string path=Path.Combine(dest,e.Name);
                if(File.Exists(path)) continue;
                using(var src=e.Open())
                using(var file=new FileStream(path,FileMode.CreateNew,FileAccess.Write)) src.CopyTo(file);
            }
        }
    }
    static void Classic(bool add) {
        using (var current=Registry.CurrentUser.OpenSubKey(Verb)) {
            if(current!=null && !String.Equals(current.GetValue("MiConnectLitePath") as string,Exe,StringComparison.OrdinalIgnoreCase))
                throw new IOException("已有其他位置的右键菜单，已保留。");
        }
        if(add) {
            using(var key=Registry.CurrentUser.CreateSubKey(Verb)) {
                key.SetValue("MiConnectLitePath",Exe);
                key.SetValue("MUIVerb","发送到手机（MiConnectLite）");
                key.SetValue("Icon","\""+Exe+"\",0");
                key.SetValue("MultiSelectModel","Document");
                key.SetValue("NeverDefault","");
                using(var cmd=key.CreateSubKey("command")) cmd.SetValue("","\""+Exe+"\" --send-to \"%1\"");
            }
        } else Registry.CurrentUser.DeleteSubKeyTree(Verb,false);
        SHChangeNotify(0x08000000,0x1000,IntPtr.Zero,IntPtr.Zero);
    }
    static void Modern() {
        var psi=new ProcessStartInfo(Path.Combine(Environment.SystemDirectory,@"WindowsPowerShell\v1.0\powershell.exe"),
            "-NoProfile -NonInteractive -Command \"Add-AppxPackage -Path $env:MCL_TEST_MSIX -AllowUnsigned -ErrorAction Stop\"");
        psi.UseShellExecute=false;
        psi.EnvironmentVariables["MCL_TEST_MSIX"]=Path.Combine(Folder,"MiConnectLite.Explorer.msix");
        psi.CreateNoWindow=true;
        using(var p=Process.Start(psi)) {
            p.WaitForExit();
            if(p.ExitCode!=0) throw new IOException("Windows 未安装共享扩展。主程序仍可使用，可通过经典右键菜单测试居中发送。");
        }
    }
    static Label Text(string text,int x,int y,int w,int h,float points,Color color) {
        return new Label {Text=text, Location=new Point(x,y), Size=new Size(w,h),Font=new Font("Microsoft YaHei UI",points),ForeColor=color};
    }
    [STAThread] static int Main(string[] args) {
        if(args.Length==1 && args[0]=="--verify-package") {
            try { Extract(Path.Combine(Environment.CurrentDirectory,"VerifyPayload")); return 0; }
            catch {return 1;}
        }
        SetProcessDPIAware();
        Application.EnableVisualStyles();
        var dark=Color.FromArgb(25,37,58);
        var gray=Color.FromArgb(78,93,116);
        var blue=Color.FromArgb(37,99,219);
        using(var f=new Form()) {
            f.SuspendLayout();
            f.AutoScaleMode=AutoScaleMode.None;
            f.Font=new Font("Microsoft YaHei UI",10);
            f.ClientSize=new Size(530,365);
            f.Text=Title;
            f.Icon=Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            f.StartPosition=FormStartPosition.CenterScreen;
            f.FormBorderStyle=FormBorderStyle.FixedDialog;
            f.MaximizeBox=false;
            f.BackColor=Color.White;
            f.ForeColor=dark;
            var classic=new CheckBox {Text="添加经典右键菜单（Shift + F10）",Checked=true,Location=new Point(28,150),Size=new Size(465,30)};
            var modern=new CheckBox {Text="安装 Windows 11 共享和应用扩展（未签名，可选）",Location=new Point(28,185),Size=new Size(470,32)};
            var run=new Button {Text="解压并运行",FlatStyle=FlatStyle.Flat,BackColor=blue,ForeColor=Color.White,Location=new Point(366,299),Size=new Size(136,40)};
            var remove=new LinkLabel {Text="移除经典右键菜单",LinkColor=blue,Location=new Point(28,309),AutoSize=true};
            var status=Text("启动后点击任务栏托盘图标打开。若已运行旧版，请先退出。",28,235,474,55,9.5f,gray);
            f.Controls.AddRange(new Control[]{Text("MiConnectLite  多设备版",26,22,472,42,18,dark),
                Text("Windows 11 x64    /    v0.2.1    /    非官方测试包",29,70,480,28,10,blue),
                Text("文件将解压到桌面的「MiConnectLite 多设备版」文件夹。",28,112,478,32,10,gray),classic,modern,status,remove,run});
            remove.LinkClicked+=delegate{
                try {Classic(false);classic.Checked=false;status.Text="已移除经典右键菜单。共享扩展可在 Windows 已安装的应用中卸载。";}
                catch(Exception e){MessageBox.Show(f,e.Message,Title);}
            };
            run.Click+=delegate{
                run.Enabled=false;
                try {
                    if(Process.GetProcessesByName("MiConnectLite").Length!=0) throw new IOException("请先在系统托盘中退出正在运行的 MiConnectLite。");
                    status.Text="正在解压程序和运行库…"; status.Refresh();
                    Extract(Folder);
                    if(classic.Checked) try{Classic(true);}catch(Exception e){MessageBox.Show(f,e.Message,Title);}
                    if(modern.Checked) {
                        status.Text="正在安装共享扩展…";status.Refresh();
                        try{Modern();}catch(Exception e){MessageBox.Show(f,e.Message,Title);}
                    }
                    Process.Start(new ProcessStartInfo(Exe){WorkingDirectory=Folder,UseShellExecute=false});
                    f.Close();
                }catch(Exception e){status.Text="未完成。请检查提示后重试。";MessageBox.Show(f,e.Message,Title);run.Enabled=true;}
            };
            f.AcceptButton=run;
            using(var g=f.CreateGraphics()) {
                float scale=g.DpiX/96f;
                f.Scale(new SizeF(scale,scale));
            }
            f.ResumeLayout(true);
            var area=Screen.FromPoint(Cursor.Position).WorkingArea;
            f.StartPosition=FormStartPosition.Manual;
            f.Location=new Point(area.Left+(area.Width-f.Width)/2,area.Top+(area.Height-f.Height)/2);
            Application.Run(f);
        }
        return 0;
    }
}
