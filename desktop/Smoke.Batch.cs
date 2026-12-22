using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using CompactDiscArchive;
using Microsoft.UI.Xaml;

internal static partial class Smoke
{
    static async Task ValidateBatch(MainWindow window, string root, string dat)
    {
        Directory.CreateDirectory(root);
        string inputs = Directory.CreateDirectory(Path.Combine(root, "inputs")).FullName;
        string one = WriteFixture(inputs, "one.cdla");
        string pair = WriteFixture(inputs, "pair.cdlas");
        window.Output.Text = root;
        window.Dat.Text = dat;
        await window.Run();
        Check(window.Report.Text.Contains("at least one batch input"), window.Report.Text);
        window.BatchInputs.Text = one;
        string wrongDat = Path.Combine(root, "wrong.dat");
        File.WriteAllText(wrongDat, File.ReadAllText(dat).Replace("disc.bin", "other.bin"));
        window.Dat.Text = wrongDat;
        await window.Run();
        Check(window.Report.Text.Contains("0 succeeded, 1 failed") && !window.Report.Text.Contains("passed SHA-256")
            && !File.Exists(Path.Combine(root, "one.cdla")), window.Report.Text);
        window.Dat.Text = dat;
        await window.Run();
        Check(window.Status.Title == "Batch Complete" && window.Report.Text.Contains("passed SHA-256 verification and the Redump DAT check"), window.Report.Text);
        string output = Path.Combine(root, "one.cdla");
        byte[] original = File.ReadAllBytes(output);
        const string title = "Replace existing archive?";
        await AnswerDialog(window, title, false, output, ".cdlap", "Cancel stops the batch");
        Check(window.Status.Title == "Cancelled" && original.SequenceEqual(File.ReadAllBytes(output)),
            "batch archive protects declined replacements");
        string first = Path.Combine(root, "first.cdla");
        string last = Path.Combine(root, "last.cdla");
        string destination = Directory.CreateDirectory(Path.Combine(root, "retry")).FullName;
        File.Copy(one, first);
        File.Copy(one, last);
        string conflict = Path.Combine(destination, "one.cdla");
        File.Copy(output, conflict);
        window.Output.Text = destination;
        window.BatchInputs.Text = first;
        window.AppendInputs([one, last]);
        await AnswerDialog(window, title, false, conflict);
        Check(window.Report.Text.Contains("1 succeeded, 0 failed, 2 unfinished")
            && File.Exists(Path.Combine(destination, "first.cdla"))
            && original.SequenceEqual(File.ReadAllBytes(conflict))
            && !File.Exists(Path.Combine(destination, "last.cdla")), window.Report.Text);
        window.BatchInputs.Text = one;
        window.AppendInputs([last]);
        await AnswerDialog(window, title, true, conflict);
        Check(window.Report.Text.Contains("2 succeeded") && File.Exists(Path.Combine(destination, "last.cdla")),
            window.Report.Text);
        window.Output.Text = root;
        window.BatchInputs.Text = one;
        window.Dat.Text = wrongDat;
        await AnswerDialog(window, title, true, output);
        Check(window.Report.Text.Contains("0 succeeded, 1 failed") && original.SequenceEqual(File.ReadAllBytes(output)),
            "batch archive protects existing files on DAT failure");
        window.Dat.Text = dat;
        await AnswerDialog(window, title, true, output);
        Check(window.Status.Title == "Batch Complete" && window.Report.Text.Contains("(replaced)")
            && window.Report.Text.Contains(".cdlap"), window.Report.Text);
        Run(new Request { action = "verify", input = output, dat = dat });
        window.BatchInputs.Text = $"{one}\r\n{output}";
        await window.Run();
        Check(window.Report.Text.Contains("2 failed") && window.Report.Text.Contains("batch input"), window.Report.Text);
        window.BatchMode.SelectedIndex = 1;
        Check(window.Preset.Visibility == Visibility.Collapsed && window.SkipDatCheck.Visibility == Visibility.Visible,
            "batch verify controls");
        window.BatchInputs.Text = $"\r\n  \"{one}\"\r\n  ";
        Check(window.BatchCount.Text == "1 input", "ignore blank lines in the input count");
        window.AppendInputs(Enumerable.Range(1, 100).Select(i => Path.Combine(root, $"missing {i}.cdla")));
        window.AppendInputs([pair]);
        Check(window.BatchCount.Text == "102 inputs", "count appended paths");
        window.SkipDatCheck.IsChecked = true;
        await window.Run();
        Check(window.Status.Title == "Batch Error" && window.Report.Text.Contains("2 succeeded, 100 failed")
            && window.Report.Text.Contains("missing 100.cdla") && window.Report.Text.Contains(pair)
            && window.Report.Text.Contains(Result.DatSkipped), window.Report.Text);
        window.BatchInputs.Text = $"{one}\r\n{pair}";
        await window.Run();
        Check(window.Status.Title == "Batch Complete" && window.Report.Text.Contains("2 succeeded, 0 failed")
            && !window.Report.Text.Contains("missing 100.cdla"), window.Report.Text);
        window.BatchMode.SelectedIndex = 2;
        window.SkipDatCheck.IsChecked = false;
        await CancelOperation(window, "Batch");
        await window.Run();
        Check(window.Status.Title == "Batch Complete" && window.Report.Text.Contains("2 succeeded")
            && File.Exists(Path.Combine(root, "one", "disc.bin")) && Directory.Exists(Path.Combine(root, "pair")),
            window.Report.Text);
        await window.Run();
        Check(window.Report.Text.Contains("2 failed") && !window.Report.Text.Contains("passed SHA-256"), window.Report.Text);
        var request = new Request { action = "batch-verify", archives = [one, pair], dat = dat };
        var stopped = Bridge.Run(request, (stage, done, total) => stage == Bridge.Stage.SelectingItem && done == 2 ? 1 : 0);
        Check(stopped.Code == 2 && stopped.message.Contains("1 succeeded, 0 failed, 1 unfinished"), stopped.message);
    }
}
