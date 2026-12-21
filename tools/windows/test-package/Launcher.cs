using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text;
using System.Windows.Forms;

[assembly: AssemblyTitle("MiConnectLite")]
[assembly: AssemblyProduct("MiConnectLite Desktop Launcher")]
[assembly: AssemblyVersion("0.2.1.2")]

internal static class Launcher {
    // Keep Explorer arguments intact, including spaces and trailing backslashes.
    static string Quote(string arg) {
        var result = new StringBuilder("\"");
        int slashes = 0;
        foreach (char c in arg) {
            if (c == '\\') { slashes++; continue; }
            result.Append('\\', c == '"' ? 2 * slashes + 1 : slashes);
            result.Append(c);
            slashes = 0;
        }
        return result.Append('\\', 2 * slashes).Append('"').ToString();
    }

    [STAThread] static int Main(string[] args) {
        try {
            var dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                                   @"Programs\MiConnectLite");
            var exe = Path.Combine(dir, "MiConnectLite.exe");
            if (!File.Exists(exe) || String.Equals(exe, Application.ExecutablePath, StringComparison.OrdinalIgnoreCase))
                throw new IOException("找不到主程序，请重新运行 MiConnectLite 安装包。");
            var start = new ProcessStartInfo(exe, String.Join(" ", Array.ConvertAll(args, Quote))) {
                WorkingDirectory = dir, UseShellExecute = false
            };
            using (var process = Process.Start(start)) { }
            return 0;
        } catch (Exception error) {
            MessageBox.Show(error.Message, "MiConnectLite");
            return 1;
        }
    }
}
