using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Windows.Forms;
[assembly: AssemblyTitle("Wist Setup")]
[assembly: AssemblyProduct("Wist")]
[assembly: AssemblyCompany("WIST-Browser")]
[assembly: AssemblyDescription("Wist Browser Installer")]
[assembly: AssemblyVersion("1.1.1.0")]
[assembly: AssemblyFileVersion("1.1.1.0")]
internal static class WistLauncher {
    [STAThread]
    private static int Main() {
        string extracted = null;
        try {
            extracted = Path.Combine(Path.GetTempPath(), "Wist-Setup-" + Guid.NewGuid().ToString("N") + ".exe");
            using (Stream input = Assembly.GetExecutingAssembly().GetManifestResourceStream("WistSetupPayload")) {
                if (input == null) throw new Exception("Встроенный установщик не найден.");
                using (FileStream output = new FileStream(extracted, FileMode.CreateNew, FileAccess.Write, FileShare.None)) input.CopyTo(output);
            }
            ProcessStartInfo info = new ProcessStartInfo(extracted);
            info.UseShellExecute = false;
            using (Process process = Process.Start(info)) { process.WaitForExit(); return process.ExitCode; }
        } catch (Exception ex) {
            MessageBox.Show("Не удалось запустить установщик Wist.\n\n" + ex.Message, "Wist Setup", MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        } finally {
            if (extracted != null) { try { if (File.Exists(extracted)) File.Delete(extracted); } catch { } }
        }
    }
}
