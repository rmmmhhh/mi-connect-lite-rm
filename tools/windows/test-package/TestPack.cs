using System;
using System.Diagnostics;
using System.ComponentModel;
using System.Text;
using System.Drawing;
using System.IO;
using System.IO.Compression;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Windows.Forms;
using Microsoft.Win32;

[assembly: AssemblyTitle("MiConnectLite 多设备版安装包")]
[assembly: AssemblyProduct("MiConnectLite")]
[assembly: AssemblyVersion("0.2.5.4")]

internal static class LanSettings {
    const string Title = "MiConnectLite · 局域网接收";
    internal static bool IsAdminTask(string[] args) {
        return args.Length==2 && args[0]=="--configure-lan";
    }

    // Pass the original user's client location even when a different admin
    // account approves UAC. Never launch the desktop client with that token.
    internal static int Configure(string path) {
        try {
            if (!File.Exists(path)) throw new IOException("找不到主程序。请先安装，或将工具放在便携版主程序旁。");
            var info=new ProcessStartInfo(Application.ExecutablePath,"--configure-lan \""+path+"\"") {
                Verb="runas", UseShellExecute=true, WorkingDirectory=Environment.SystemDirectory
            };
            using (var p=Process.Start(info)) {
                p.WaitForExit();
                if (p.ExitCode!=0) throw new IOException("未完成接收配置。请检查管理员权限、网络和系统策略，稍后可单独修复。");
            }
            return 0;
        } catch (Win32Exception e) {
            if (e.NativeErrorCode==1223) return 2;
            MessageBox.Show(e.Message,Title); return 1;
        } catch (Exception e) { MessageBox.Show(e.Message,Title); return 1; }
    }

    internal static int Admin(string path) {
        try {
            // Both the script and its entry point are fixed resources. The path
            // is data only, never interpolated into commands or script text.
            var ps=new ProcessStartInfo(Path.Combine(Environment.SystemDirectory,@"WindowsPowerShell\v1.0\powershell.exe"),
                "-NoLogo -NoProfile -NonInteractive -STA -Command \"[Console]::InputEncoding=[Text.Encoding]::UTF8; & ([scriptblock]::Create([Console]::In.ReadToEnd())) -Client $env:MCL_LAN_CLIENT\"") {
                WorkingDirectory=Environment.SystemDirectory,UseShellExecute=false,
                RedirectStandardInput=true,CreateNoWindow=true
            };
            ps.EnvironmentVariables["MCL_LAN_CLIENT"]=path;
            using(var script=Assembly.GetExecutingAssembly().GetManifestResourceStream("LanReceive.ps1"))
            using(var p=Process.Start(ps)) {
                using(var input=p.StandardInput) {
                    using(var reader=new StreamReader(script,Encoding.UTF8,true)) {
                        var bytes=Encoding.UTF8.GetBytes(reader.ReadToEnd());
                        input.BaseStream.Write(bytes,0,bytes.Length);
                    }
                }
                p.WaitForExit();
                return p.ExitCode;
            }
        } catch(Exception e) { MessageBox.Show(e.Message,Title); return 1; }
    }
}

internal static class TestPack {
    const string Title = "MiConnectLite 多设备版";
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
    // Upgrade only exact files shipped in known builds. Never overwrite a customized
    // file based on its name, or a shortcut pointing to another application.
    static bool PreviousFile(string path) {
        if((File.GetAttributes(path)&FileAttributes.ReparsePoint)!=0) return false;
        string digest;
        using(var input=File.OpenRead(path))
        using(var hash=SHA256.Create()) digest=BitConverter.ToString(hash.ComputeHash(input)).Replace("-","");
        switch(Path.GetFileName(path)) {
            case "MiConnectLite.exe": return digest=="7AE62D39B7D7DA04E93B2D2B63375426EEC96EA9EB83BB0BE4E0453BCD36B558" || digest=="B546DE713D74A9123894D329E4110ABEF5F7435646CB45CF31D525F52CF39B9C" || digest=="913D1DA27CC457D405EEE740CB97C26CC892B1B18B17F77AC2B50A3E29969344" || digest=="AF51AD38B69D738C77B2E430F54871A4A10909325CCBF84CDD6A73404083D97C" || digest=="8B1E70720FEBD70425A9334089A7368947FEE4258F80A68C09ED69A6FC26A8D3" || digest=="BADC315CBD2E0A7E31ED2B028753E9D2B4919B2E4B050B7CE161488D127416B8" || digest=="9A6EE95C25971AC5EACFDFDDD6A797C57C5674B2EA1B9931703E594D62653966" || digest=="CCF24930D757266A3AF87C3BD1F85592D4D5EED1753E6D8655971FDFD364A510" || digest=="953975EBE0A9CACC211FDD463279E17C34D7E06DC47AF1548F8404B3478DC8D7" || digest=="20B46C444612894F3C44CB792940275EECE5F2F65EF455673281B758202E8E4D" || digest=="78BCADA7DA97230379454AD95E40FA85C192AED79A31476531DEDB2B1796E25B" || digest=="7871455045F24718809F5FA92C6C559B1AA1CBB3588C8EE12355AA362B795D86" || digest=="3DC463D72CCE35BDF94759032D6E19330D1EA8DB6D949D744E4205CC1DD49805" || digest=="420F2B99FB90E12482A45588F3395CDB4F5B8EB211A036B3A70258257870BF78" || digest=="BE696698DFA308416B8C0551B4CDCAE975F4057AED28CF7513607CFAE8571895" || digest=="F46280B994351D40D3468061AA43D27132F4677F5001D73E138D160DF2A404E8" || digest=="A90AC91D9C600BFF7B52D60F18F98BF5A542FACA3E01CAD2B41B582E211D4797" || digest=="5462910809B2A851186ED81558123593AC3BD3455C879D510CE19ABECD6917A4";
            case "测试说明.txt": return digest=="27E79709E341CF25D647D6314622094A5D84EE778BA7DCB19666B07C94390E18" || digest=="49832EABBE98A9AC86C91AE564E62EE889DAA1A52D5DB9111386717B4D92808D" || digest=="D58B8C1537FEB8FFBE411659D0E8A9C851FD01176794007B25E8F07933647173" || digest=="84EEDF2EB9108F6C1E5B5C7903DAF7E98B7EDD038958FDE5BC707B102CEB39D6";
            case "MiConnectLite.Explorer.msix": return digest=="9211A6A52DACFA97CA16FBD4C4A57CC200664AA984A2777DB7C794D753226D12" || digest=="0B7278AA8E5328958A5CA0F45D86520BFFC2912A033BA83500C2E82BDE5FFBC7" || digest=="AD4903CC6720AF787F1120152197BD55AE6F0B6191C769C8E16398DBD06BB944" || digest=="DE1F0014339142B969811E5914A84D1FC81ABBF3AAFC702B39CFED7B83523C68" || digest=="4595DD6C17BB2D35EC174C9536FA28E6C0217C79532638AE16F06F3621F74266" || digest=="A41992917C5260EDD28C0E0A031B9F642550C9800D4448A38888E31E9061401B" || digest=="AFD47C9CFA1AB4DCEFBE5BDFFFFC78FE8E9904B8B90E39677CB200EE7C57A732" || digest=="20C46E2A091C7C0F475BC9B1830D781E1617A432BC0D5445056B33BAB88C37B8" || digest=="06154B5E59A6CB812ADE79FD5AB93DB5A215ED534CA7F5113BA79B0F36030401" || digest=="3498D4D7E9B387ADE4663C5C151558A897F704A02E6B4431F159C8DB51FD9D47" || digest=="06F9EF8A0E92EF3AD0EDC992CF5524633BFEF21DA4D4422A1D23F1D1AECC0822" || digest=="1E777EE51B1C3FC5E0B981FBD4458BA2EACB418598371885C65E0669E0809378" || digest=="89A4C93BFC72D445D9B128005F92031D7A954D7874F4D7650189AAA382388ECD" || digest=="F204C2D82F6F5DB577FFE950FC812A7F70C629D0C91A807CA23E7827579ADB70";
            case "使用说明.txt": return digest=="531442A346708381D8EA4C83B6680AD2DD1BA870A83D62A497A730908D6F0E00" || digest=="77BF1E63336F158F4961AA9EA3A4E346C7944977B51BBF8582020756D34772BE" || digest=="F2F766101BA66EAD587ED6C2ADBB299D34B2F16904BE82C0795F65762A471D5E" || digest=="6A23AB2A99AB3482ECB9422FF2899EDD168BE64B74FBFB6A0F088C2851608F23" || digest=="C4C8EB5938F37225EF8712981FACA9BE13ED7245F2D0F843C49C87B5DCC86DEA" || digest=="B3D8FFE7B311C61CD62953491CBB6BB53E88F374D3A623985C3F37F78D20CDB4" || digest=="A1FC0A17151D392390657B9D5C65507003370814C5CEE98A16C8E6BA80B42BD9" || digest=="EBDF6A901D7CE204D0F85E642AADC09A490A02DAF7A7053773E3B857608E5260" || digest=="64B202CC75F1598745B7F1D40100B9676CD5B79CC2B5D78205F94AC2F936C043" || digest=="1E34AFFD6102501CFC890A5E50CF70E4B2A965E0ADB978C3F889BECE483F3994";
            default: return false;
        }
    }
    static void Extract(string dest, bool includeExtension) {
        var updates=new System.Collections.Generic.HashSet<string>();
        var backup=Path.Combine(BackupRoot,"Update-"+Guid.NewGuid().ToString("N"));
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
                using(var src=e.Open()) if(Hash(old)!=Hash(src)) {
                    if(SamePath(dest,Folder) && PreviousFile(path)) { updates.Add(path); continue; }
                    throw new IOException("发现同名的其他版本，已保留原文件。请先备份并移走冲突文件。\n"+e.Name);
                }
            }
            foreach(var e in archive.Entries) {
                if(!includeExtension && e.FullName=="MiConnectLite.Explorer.msix") continue;
                string path=Path.Combine(dest,e.Name);
                if(updates.Contains(path)) {
                    Directory.CreateDirectory(backup);
                    string staged=Path.Combine(backup,e.Name+".new");
                    using(var src=e.Open())
                    using(var file=new FileStream(staged,FileMode.CreateNew,FileAccess.Write)) src.CopyTo(file);
                    if(!PreviousFile(path)) throw new IOException("文件发生变化，已停止更新。");
                    File.Replace(staged,path,Path.Combine(backup,e.Name));
                    continue;
                }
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
                if(SamePath(desktop,Desktop) && (File.GetAttributes(path)&FileAttributes.ReparsePoint)==0) {
                    using(var input=File.OpenRead(path))
                    using(var digest=SHA256.Create())
                    {
                        string known=BitConverter.ToString(digest.ComputeHash(input)).Replace("-","");
                        if(known=="A6AB58E0BC33241ABA24E300B832F15BEDD368D327B380927394529973CFCA10" ||
                           known=="2F36784C5DB1C84F282C4F5C0285157F8B57563F0F780E154532A5DF945BBB0E" ||
                           known=="0C8D03D6E1942DCFEB4748BEC226D69A42E288FC65B808BC5D676B189BA1D08A" ||
                           known=="1C2465DA074E601945D400470C75A84FFF12E5AFA8851F82CF5AEDE815C9E6B9" ||
                           known=="5AAB5E13B93A3D59AF841670CECCCD941686FDC2614C3A7CF88A0C9624ECF31B" ||
                           known=="0123B4E444EBBA02C1F9C8556EF5145574266D9973D2C313614B7BF81B64450E" ||
                           known=="4B6DC7CBBF26210536D4D78258E204C11B1C673466E00FBFE2F393E79C175CA6" ||
                           known=="4E881D66E3FA02495217BA22E31D19638513C189907BA0CA7E8C99167EEE7A5C" ||
                           known=="2653F76C4E3E43906CE444BD8DFC809DF520AD764D0206E6ECD2DD51A3B4E904" ||
                           known=="247B5BEB73207D6A789DBC6C90D822A0A414567E94908572138E9FE69DA4EC85" ||
                           known=="4F576EC5074EAA32427AEF3671E52C60D99A5155CB8C42A1650597E64AD3806E" ||
                           known=="7D73F9EE97284BCD05CE2CC4AFA351B93500C86CD108D4FF776A5DF5346BF9BE" ||
                           known=="88E4FC39C13A94106B5D9B72C2AD41ECC2AF995CC1954ABF501CD652C66E7EE0" ||
                           known=="FC83A48305B46F1CD89694BF924B52D8F565CD638A66D5D0E1C012F16F0B1225") return;
                    }
                }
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
    // Before 1.0.2.0 both activation handlers used the retired Desktop folder.
    // Query the user's actual registration, not an MSIX left on disk.
    const string ExplorerFamily = "MiConnectLite.LocalExplorer_c9hwg291w2z9m";
    static readonly Version LocalClientExtension = new Version(1,0,2,0);
    [DllImport("kernel32.dll",CharSet=CharSet.Unicode,ExactSpelling=true)]
    static extern int GetPackagesByPackageFamily(string family,ref uint count,
        [Out] IntPtr[] names,ref uint length,[Out] char[] buffer);

    static Version RegisteredExtension() {
        uint count=0,length=0;
        if(GetPackagesByPackageFamily(ExplorerFamily,ref count,null,ref length,null)!=122 ||
           count==0 || length==0) return null;
        var buffer=new char[length];
        if(GetPackagesByPackageFamily(ExplorerFamily,ref count,new IntPtr[count],ref length,buffer)!=0)
            return null;
        Version latest=null;
        foreach(string name in new string(buffer).Split('\0')) {
            var parts=name.Split('_');
            Version version;
            if(parts.Length==5 && parts[0]+"_"+parts[4]==ExplorerFamily &&
               Version.TryParse(parts[1],out version) && (latest==null || version>latest))
                latest=version;
        }
        return latest;
    }
    static bool NeedsExtensionUpdate(Version installed) {
        return installed!=null && installed<LocalClientExtension;
    }
    static int RegisterExtension(string originalUser) {
        // A different UAC account would register the extension for the wrong user.
        using(var identity=WindowsIdentity.GetCurrent())
            if(identity.User.Value!=originalUser ||
               !new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator)) return 2;
        string path=Path.Combine(Folder,"MiConnectLite.Explorer.msix");
        using(var payload=Assembly.GetExecutingAssembly().GetManifestResourceStream("Payload.zip"))
        using(var archive=new ZipArchive(payload,ZipArchiveMode.Read))
        using(var source=archive.GetEntry("MiConnectLite.Explorer.msix").Open())
        using(var file=File.OpenRead(path)) {
            if(Hash(source)!=Hash(file)) return 3;
            var psi=new ProcessStartInfo(Path.Combine(Environment.SystemDirectory,@"WindowsPowerShell\v1.0\powershell.exe"),
                "-NoProfile -NonInteractive -Command \"Add-AppxPackage -Path $env:MCL_TEST_MSIX -AllowUnsigned -ErrorAction Stop\"");
            psi.UseShellExecute=false;
            psi.WorkingDirectory=Environment.SystemDirectory;
            psi.EnvironmentVariables["MCL_TEST_MSIX"]=path;
            psi.CreateNoWindow=true;
            using(var p=Process.Start(psi)) {
                p.WaitForExit();
                return p.ExitCode;
            }
        }
    }
    static void Modern() {
        if (!CanInstallExtension(Environment.OSVersion.Version.Build)) throw new NotSupportedException("请使用经典右键菜单。");
        using(var identity=WindowsIdentity.GetCurrent()) {
            var info=new ProcessStartInfo(Application.ExecutablePath,"--register-explorer "+identity.User.Value) {
                Verb="runas", UseShellExecute=true, WorkingDirectory=Environment.SystemDirectory
            };
            using(var p=Process.Start(info)) {
                p.WaitForExit();
                if(p.ExitCode==2) throw new IOException("请使用当前用户确认管理员权限。其他管理员账号无法代为注册本用户的扩展。");
                var installed=RegisteredExtension();
                if(p.ExitCode!=0 || installed==null || NeedsExtensionUpdate(installed))
                    throw new IOException("共享扩展未更新。请使用 Shift + F10 的经典右键菜单，或重新安装并批准扩展更新。");
            }
        }
        SHChangeNotify(0x08000000,0x1000,IntPtr.Zero,IntPtr.Zero);
    }
    static Label Text(string text,int x,int y,int w,int h,float points,Color color) {
        return new Label {Text=text, Location=new Point(x,y), Size=new Size(w,h),Font=new Font("Microsoft YaHei UI",points),ForeColor=color};
    }
    [STAThread] static int Main(string[] args) {
        if(LanSettings.IsAdminTask(args)) return LanSettings.Admin(args[1]);
        if(args.Length==2 && args[0]=="--register-explorer") {
            if(!CanInstallExtension(Environment.OSVersion.Version.Build)) return 1;
            try { return RegisterExtension(args[1]); } catch { return 1; }
        }
        if(args.Length==1 && args[0]=="--verify-package") {
            try {
                if(CanInstallExtension(19045) || CanInstallExtension(21999) ||
                   !CanInstallExtension(22000) || !CanInstallExtension(26100)) return 2;
                if(NeedsExtensionUpdate(null) || !NeedsExtensionUpdate(new Version(1,0,1,0)) ||
                   NeedsExtensionUpdate(new Version(1,0,2,0)) || NeedsExtensionUpdate(new Version(2,0,0,0))) return 6;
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
            f.ClientSize=new Size(530,442);
            f.Text=Title;
            f.Icon=Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            f.StartPosition=FormStartPosition.CenterScreen;
            f.FormBorderStyle=FormBorderStyle.FixedDialog;
            f.MaximizeBox=false;
            f.BackColor=Color.White;
            f.ForeColor=dark;
            var classic=new CheckBox {Text="添加经典右键菜单（Shift + F10）",Checked=true,Location=new Point(28,150),Size=new Size(465,30)};
            var modern=new CheckBox {Text="安装 Windows 11 右键与共享扩展（未签名，需管理员确认）",Location=new Point(28,185),Size=new Size(470,32)};
            var installed=modernAvailable ? RegisteredExtension() : null;
            if(NeedsExtensionUpdate(installed)) {
                modern.Checked=true;
                modern.Text="修复旧版右键与共享扩展（未签名，需管理员确认）";
            } else if(installed!=null) {
                modern.Enabled=false;
                modern.Text="已安装兼容的右键与共享扩展 "+installed+"，无需更新";
            }
            if(!modernAvailable) {
                classic.Text="添加右键菜单「发送到手机（MiConnectLite）」";
                modern.Visible=false;
                f.Controls.Add(Text("选中文件或文件夹，右键即可选择手机。",28,186,470,34,10,gray));
            }
            var network=new CheckBox {Text="配置局域网文件接收（需管理员确认）",Checked=true,Location=new Point(28,220),Size=new Size(475,32)};
            var repair=new LinkLabel {Text="修复或撤销接收设置",LinkColor=blue,Location=new Point(28,337),AutoSize=true};
            var run=new Button {Text="安装并运行",FlatStyle=FlatStyle.Flat,BackColor=blue,ForeColor=Color.White,Location=new Point(366,369),Size=new Size(136,40)};
            var remove=new LinkLabel {Text="移除经典右键菜单",LinkColor=blue,Location=new Point(28,380),AutoSize=true};
            var status=Text("请先从托盘退出旧版。识别到旧版桌面文件夹时会将其完整备份到本地应用目录。",28,287,474,45,9.5f,gray);
            f.Controls.AddRange(new Control[]{Text("MiConnectLite  多设备版",26,22,472,42,18,dark),
                Text((modernAvailable ? "Windows 11" : "Windows 10")+" x64    /    0.2.5 正式版 · 非官方",29,70,480,28,10,blue),
                Text("桌面只放 MiConnectLite.exe，程序文件安装到当前用户目录。",28,112,478,32,10,gray),classic,modern,network,
                Text("仅在可信网络上允许接收。取消授权仍可运行主程序。",28,254,478,28,9.5f,gray),
                status,repair,remove,run});
            repair.LinkClicked+=delegate {
                if(!File.Exists(Exe)) {status.Text="本机尚未安装，请先点击「安装并运行」。";return;}
                status.Text="正在打开接收配置…";status.Refresh();
                int result=LanSettings.Configure(Exe);
                status.Text=result==0 ? "接收配置窗口已关闭。" : "未完成接收配置，可以再次点击修复。";
            };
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
                    if(network.Checked) {
                        status.Text="请选择手机所在的可信网络…";status.Refresh();
                        LanSettings.Configure(Exe);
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
