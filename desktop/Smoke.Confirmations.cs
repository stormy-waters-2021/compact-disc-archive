using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using CompactDiscArchive;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

internal static partial class Smoke
{
    static async Task AnswerDialog(MainWindow window, string title, bool replace, params string[] details)
    {
        int prompts = 0;
        ContentDialog dialog = null;
        bool locked = false;
        await window.Run(prompt => {
            prompts++;
            dialog = prompt;
            locked = !window.Start.IsEnabled && !window.Fields.IsEnabled;
            return Task.FromResult(replace ? ContentDialogResult.Primary : ContentDialogResult.None);
        }).WaitAsync(TimeSpan.FromSeconds(15));
        Check(prompts == 1 && window.Start.IsEnabled && window.Fields.IsEnabled
            && window.Cancel.Visibility == Visibility.Collapsed, title + " after dismissal: " + window.Report.Text);
        string text = dialog.Content is StackPanel panel
            ? ((TextBlock)panel.Children[0]).Text + "\n" + ((TextBlock)((ScrollViewer)panel.Children[1]).Content).Text
            : (string)dialog.Content;
        Check((string)dialog.Title == title && details.All(text.Contains), title + " contents: " + text);
        Check(dialog.DefaultButton == ContentDialogButton.Close && locked
            && dialog.PrimaryButtonText == "Replace" && dialog.CloseButtonText == "Cancel", title + " controls");
    }

    static async Task ValidateConfirmations(MainWindow window, string root)
    {
        Directory.CreateDirectory(root);
        var items = window.Navigation.MenuItems.OfType<NavigationViewItem>().ToDictionary(item => (string)item.Tag);
        string source = WriteFixture(root, "one.cdla");
        string invalid = Path.Combine(root, "invalid.cdla");
        string output = Path.Combine(root, "second.cdla");
        string set = WriteFixture(root, "pair.cdlas");
        string dat = WriteFixture(root, "discs.dat");
        byte[] original = File.ReadAllBytes(source);
        File.WriteAllText(invalid, "old archive");
        window.Navigation.SelectedItem = items["archive"];
        while (window.DiscList.Items.Count > 0)
        {
            window.DiscList.SelectedIndex = 0;
            window.RemoveDisc(null, null);
        }
        window.AddDiscs(new[] { source });
        window.Dat.Text = dat;
        window.Output.Text = invalid;
        const string title = "Replace existing archive?";
        await AnswerDialog(window, title, true, invalid, ".cdlap");
        Check(window.Status.Severity == InfoBarSeverity.Error && window.Report.Text.Contains("Only a single-disc CDLA")
            && File.ReadAllText(invalid) == "old archive", "Refuse to replace a non-archive");
        string second = Path.Combine(root, "second");
        Run(new Request { action = "extract", input = set, disc = 2, output = second, dat = dat });
        window.Output.Text = output;
        Run(new Request { action = "archive", input = second, output = output, dat = dat });
        byte[] previous = File.ReadAllBytes(output);
        await AnswerDialog(window, title, false, output, ".cdlap");
        Check(!window.Status.IsOpen && File.ReadAllBytes(output).SequenceEqual(previous), "Preserve declined archive");
        await AnswerDialog(window, title, true, output, ".cdlap");
        Check(window.Status.Title == "Archive Replaced and Verified" && window.Report.Text.Contains("with Protect"),
            window.Report.Text);
        Run(new Request { action = "verify", input = output, dat = dat });

        string folder = Path.Combine(root, "extract");
        Directory.CreateDirectory(folder);
        string conflict = Path.Combine(folder, "disc.bin");
        string other = Path.Combine(folder, "keep.txt");
        File.WriteAllText(conflict, "old");
        File.WriteAllText(other, "keep");
        window.Navigation.SelectedItem = items["extract"];
        window.Source.Text = output;
        window.Dat.Text = dat;
        window.SkipDatCheck.IsChecked = false;
        window.Output.Text = folder;
        await AnswerDialog(window, "Replace existing file?", false, folder, "disc.bin");
        Check(window.Status.Title == "Cancelled" && File.ReadAllText(conflict) == "old"
            && Directory.GetFileSystemEntries(folder).Length == 2, "Declined extraction");
        File.WriteAllText(Path.Combine(folder, "disc.cue"), "old cue");
        await AnswerDialog(window, "Replace 2 existing files?", true, folder, "disc.bin", "disc.cue");
        Check(window.Status.Title == "Files Restored and Verified" && File.ReadAllText(other) == "keep"
            && File.ReadAllBytes(source).SequenceEqual(original), "Preserve unrelated files and input");
        string reference = Path.Combine(root, "reference");
        Run(new Request { action = "extract", input = source, output = reference, dat = dat });
        foreach (string file in Directory.GetFiles(reference))
            Check(File.ReadAllBytes(Path.Combine(folder, Path.GetFileName(file))).SequenceEqual(File.ReadAllBytes(file)),
                "Replaced file differs from original: " + file);

        string setFolder = Path.Combine(root, "set");
        Directory.CreateDirectory(Path.Combine(setFolder, "disc-02"));
        string nested = Path.Combine(setFolder, "disc-02", "disc.bin");
        string playlist = Path.Combine(setFolder, "discs.m3u");
        File.WriteAllText(nested, "old track");
        File.WriteAllText(playlist, "old playlist");
        window.Source.Text = set;
        window.Output.Text = setFolder;
        await AnswerDialog(window, "Replace 2 existing files?", false, setFolder, @"disc-02\disc.bin", "discs.m3u");
        Check(window.Status.Title == "Cancelled" && File.ReadAllText(nested) == "old track"
            && File.ReadAllText(playlist) == "old playlist"
            && Directory.GetFileSystemEntries(setFolder, "*", SearchOption.AllDirectories).Length == 3,
            "Declined set extraction");
        Console.WriteLine("Checked simulated Cancel and Replace responses for archive and extraction prompts");
    }
}
