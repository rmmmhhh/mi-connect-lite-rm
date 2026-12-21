using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("MiConnectLite 多设备测试包")]
[assembly: AssemblyProduct("MiConnectLite")]
[assembly: AssemblyVersion("0.2.1.2")]

internal static class TestPack {
    const string Title = "MiConnectLite 多设备测试版";
    const string Verb = @"Software\Classes\AllFilesystemObjects\shell\MiConnectLite.SendToPhone";
    const string FolderName = "MiConnectLite 多设备版";
    static readonly string Desktop = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    static readonly string Programs = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Programs");
    static readonly string Folder = Path.Combine(Programs, "MiConnectLite");
    static readonly string OldFolder = Path.Combine(Desktop, FolderName);
    static readonly string OldExe = Path.Combine(OldFolder, "MiConnectLite.exe");
    static readonly string BackupRoot = Path.Combine(Programs, "MiConnectLite-Backups");
    static readonly string Exe = Path.Combine(Folder,"MiConnectLite.exe");
    [DllImport("shell32.dll")] static extern void SHChangeNotify(int id, uint flags, IntPtr a, IntPtr b);
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();

    static string Hash(Stream stream) {
        using (var h=SHA256.Create()) return Convert.ToBase64String(h.ComputeHash(stream));
    }
    static void Extract(string dest, bool includeExtension) {
        Directory.CreateDirectory(dest);
        if ((File.GetAttributes(dest) & FileAttributes.ReparsePoint)!=0) throw new IOException("请使用普通文件夹。");
        using(var stream=Assembly.GetExecutingAssembly().GetManifestResourceStream("Payload.zip"))
        using(var archive=new ZipArchive(stream,ZipArchiveMode.Read)) {
            foreach(var e in archive.Entries) {
                if(!includeExtension && e.FullName=="MiConnectLite.Explorer.msix") continue;
                if(e.Name!=e.FullName || e.Name=="" || e.Name.Contains(":")) throw new IOException("文件列表无效。");
                string path=Path.Combine(dest,e.Name);
                if(!File.Exists(path)) continue;
                using(var old=File.OpenRead(path))
                using(var src=e.Open()) if(Hash(old)!=Hash(src)) throw new IOException("发现同名的其他版本，已保留原文件。请先备份并移走冲突文件。\n"+e.Name);
            }
            foreach(var e in archive.Entries) {
                if(!includeExtension && e.FullName=="MiConnectLite.Explorer.msix") continue;
                string path=Path.Combine(dest,e.Name);
                if(File.Exists(path)) continue;
                using(var src=e.Open())
                using(var file=new FileStream(path,FileMode.CreateNew,FileAccess.Write)) src.CopyTo(file);
            }
        }
    }
    static bool SamePath(string a, string b) {
        return String.Equals(a,b,StringComparison.OrdinalIgnoreCase);
    }
    static bool IsLegacyInstall(string dir) {
        string client=Path.Combine(dir,"MiConnectLite.exe");
        if(!File.Exists(client) || !File.Exists(Path.Combine(dir,"vcruntime140.dll")) ||
           !File.Exists(Path.Combine(dir,"测试说明.txt")) ||
           (File.GetAttributes(dir)&FileAttributes.ReparsePoint)!=0) return false;
        using(var input=File.OpenRead(client))
        using(var digest=SHA256.Create()) {
            var hex=BitConverter.ToString(digest.ComputeHash(input)).Replace("-","");
            // Only migrate previously distributed builds, never a folder by name alone.
            return hex=="385366EE3EF09DD3C82C9706948C5F91B6D014412AF2BBABB94DB918841A095B" ||
                   hex=="98919C410DD3060036D7235E3F0F24E77D7C62D29641733936362012798BADA5" ||
                   hex=="5462910809B2A851186ED81558123593AC3BD3455C879D510CE19ABECD6917A4";
        }
    }
    static void DesktopEntry(string desktop) {
        string path=Path.Combine(desktop,"MiConnectLite.exe");
        using(var resource=Assembly.GetExecutingAssembly().GetManifestResourceStream("DesktopLauncher.exe")) {
            if(File.Exists(path)) {
                using(var old=File.OpenRead(path)) if(Hash(old)==Hash(resource)) return;
                throw new IOException("桌面已有其他 MiConnectLite.exe，已保留。请先将它移到其他位置再安装。");
            }
            string tmp=path+"."+Guid.NewGuid().ToString("N")+".tmp";
            try {
                using(var output=new FileStream(tmp,FileMode.CreateNew,FileAccess.Write)) resource.CopyTo(output);
                File.Move(tmp,path);
            } finally { if(File.Exists(tmp)) File.Delete(tmp); }
        }
    }
    static void UpdateLegacyLinks() {
        using(var run=Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Run",true)) {
            if(run!=null && SamePath(run.GetValue("MiConnectLite") as string,"\""+OldExe+"\""))
                run.SetValue("MiConnectLite","\""+Exe+"\"");
        }
        var link=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.SendTo),"小米手机（MiConnectLite）.lnk");
        if(File.Exists(link)) {
            dynamic shell=Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell",true));
            dynamic shortcut=shell.CreateShortcut(link);
            if(SamePath((string)shortcut.TargetPath,OldExe) && (string)shortcut.Arguments=="--send-to") {
                shortcut.TargetPath=Exe;
                shortcut.WorkingDirectory=Folder;
                shortcut.IconLocation=Exe+",0";
                shortcut.Save();
            }
        }
    }
    static void Install(bool classic, bool modern) {
        if(Process.GetProcessesByName("MiConnectLite").Length!=0)
            throw new IOException("请先在系统托盘中退出正在运行的 MiConnectLite。");
        bool legacy=IsLegacyInstall(OldFolder);
        Extract(Folder,modern);
        DesktopEntry(Desktop);
        bool oldMenu=SamePath(
            Registry.GetValue(@"HKEY_CURRENT_USER\"+Verb,"MiConnectLitePath",null) as string,OldExe);
        if(classic || oldMenu) Classic(classic);
        if(legacy) {
            UpdateLegacyLinks();
            Directory.CreateDirectory(BackupRoot);
            // Keep the whole previous directory intact, including any user additions.
            if(SamePath(Path.GetPathRoot(OldFolder),Path.GetPathRoot(BackupRoot))) {
                Directory.Move(OldFolder,Path.Combine(BackupRoot,"Desktop-"+Guid.NewGuid().ToString("N")));
            } else {
                throw new IOException("新版已安装。旧桌面目录在另一磁盘，已原样保留，请手动移到备份位置。");
            }
        }
    }
    static void LaunchClient() {
        // Explorer sends WM_COPYDATA at desktop integrity. An elevated installer
        // must not pass its admin token to the resident tray process.
        using(var identity=WindowsIdentity.GetCurrent()) {
            if(new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator)) {
                var explorer=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows),"explorer.exe");
                Process.Start(new ProcessStartInfo(explorer,"\""+Exe+"\"") {
                    WorkingDirectory=Environment.SystemDirectory,UseShellExecute=false
                });
                return;
            }
        }
        Process.Start(new ProcessStartInfo(Exe){WorkingDirectory=Folder,UseShellExecute=false});
    }
    static void Classic(bool add) {
        using (var current=Registry.CurrentUser.OpenSubKey(Verb)) {
            if(current!=null && !SamePath(current.GetValue("MiConnectLitePath") as string,Exe)
                   && !SamePath(current.GetValue("MiConnectLitePath") as string,OldExe))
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
    // Match the minimum build in explorer/AppxManifest.xml.
    static bool CanInstallExtension(int build) { return build >= 22000; }
    static void Modern() {
        if (!CanInstallExtension(Environment.OSVersion.Version.Build)) throw new NotSupportedException("请使用经典右键菜单。");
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
            try {
                if(CanInstallExtension(19045) || CanInstallExtension(21999) ||
                   !CanInstallExtension(22000) || !CanInstallExtension(26100)) return 2;
                Extract(Path.Combine(Environment.CurrentDirectory,"VerifyPayload"), true);
                var classicOnly=Path.Combine(Environment.CurrentDirectory,"VerifyClassic");
                Extract(classicOnly, false);
                string msix=Path.Combine(classicOnly,"MiConnectLite.Explorer.msix");
                if(File.Exists(msix) || !File.Exists(Path.Combine(classicOnly,"MiConnectLite.exe"))) return 3;
                using(File.Create(msix)) {}
                try { Extract(classicOnly, false); }
                finally { File.Delete(msix); }
                var desktop=Directory.CreateDirectory(Path.Combine(Environment.CurrentDirectory,"VerifyDesktop")).FullName;
                DesktopEntry(desktop);
                DesktopEntry(desktop);
                var conflict=Directory.CreateDirectory(Path.Combine(Environment.CurrentDirectory,"VerifyConflict")).FullName;
                var existing=Path.Combine(conflict,"MiConnectLite.exe");
                using(File.Open(existing,FileMode.CreateNew)) {}
                try { DesktopEntry(conflict); return 4; } catch(IOException) {}
                if(new FileInfo(existing).Length!=0) return 5;
                return 0;
            }
            catch {return 1;}
        }
        bool modernAvailable=CanInstallExtension(Environment.OSVersion.Version.Build);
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
            if(modernAvailable && File.Exists(Path.Combine(OldFolder,"MiConnectLite.Explorer.msix"))) {
                modern.Text="更新 Windows 11 共享扩展（旧版已安装时请勾选）";
            }
            if(!modernAvailable) {
                classic.Text="添加右键菜单「发送到手机（MiConnectLite）」";
                modern.Visible=false;
                f.Controls.Add(Text("选中文件或文件夹，右键即可选择手机。",28,186,470,34,10,gray));
            }
            var run=new Button {Text="安装并运行",FlatStyle=FlatStyle.Flat,BackColor=blue,ForeColor=Color.White,Location=new Point(366,299),Size=new Size(136,40)};
            var remove=new LinkLabel {Text="移除经典右键菜单",LinkColor=blue,Location=new Point(28,309),AutoSize=true};
            var status=Text("请先从托盘退出旧版。识别到旧版桌面文件夹时会将其完整备份到本地应用目录。",28,235,474,55,9.5f,gray);
            f.Controls.AddRange(new Control[]{Text("MiConnectLite  多设备版",26,22,472,42,18,dark),
                Text((modernAvailable ? "Windows 11" : "Windows 10")+" x64    /    非官方测试包",29,70,480,28,10,blue),
                Text("桌面只放 MiConnectLite.exe，程序文件安装到当前用户目录。",28,112,478,32,10,gray),classic,modern,status,remove,run});
            remove.LinkClicked+=delegate{
                try {Classic(false);classic.Checked=false;status.Text=modernAvailable ? "已移除经典右键菜单。共享扩展可在 Windows 已安装的应用中卸载。" : "已移除右键菜单。";}
                catch(Exception e){MessageBox.Show(f,e.Message,Title);}
            };
            run.Click+=delegate{
                run.Enabled=false;
                try {
                    status.Text="正在安装程序和桌面启动器…"; status.Refresh();
                    Install(classic.Checked,modernAvailable && modern.Checked);
                    if(modernAvailable && modern.Checked) {
                        status.Text="正在安装共享扩展…";status.Refresh();
                        try{Modern();}catch(Exception e){MessageBox.Show(f,e.Message,Title);}
                    }
                    LaunchClient();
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
