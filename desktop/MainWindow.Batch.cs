using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.Windows.Storage.Pickers;

namespace CompactDiscArchive;

public sealed partial class MainWindow
{
    private string BatchAction => "batch-" + ((string)BatchMode.SelectedItem).ToLowerInvariant();

    private void ConfigureBatch()
    {
        if (action != "batch") return;
        bool archive = BatchAction == "batch-archive";
        bool verify = BatchAction == "batch-verify";
        Heading.Text = "Batch Actions";
        Hint.Text = archive
            ? "Create one .cdla per disc folder or archive. You’ll be asked before replacing an existing archive."
            : verify ? "Verify SHA-256 checksums for every disc in the selected archives and sets."
                     : "Extract each .cdla archive or .cdlas set into its own new folder.";
        Start.Content = "Start Batch";
        AccuracyWarning.Visibility = ShowWhen(verify);
        BatchFolders.Visibility = Preset.Visibility = ShowWhen(archive);
        OutputRow.Visibility = ShowWhen(!verify);
        Output.Header = "Existing Destination Folder";
        SkipDatCheck.Visibility = ShowWhen(!archive);
        if (archive) SkipDatCheck.IsChecked = false;
        DatRow.IsEnabled = SkipDatCheck.IsChecked != true;
        Dat.Header = archive ? "Redump DAT (Required)" : "Redump DAT";
        Status.IsOpen = false;
    }

    private string[] BatchLines() => BatchInputs.Text
        .Split(['\r', '\n'], StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries);

    private string[] BatchPaths() => BatchLines()
        .Select(path => Path.GetFullPath(path.Trim('"'))).ToArray();

    internal void AppendInputs(IEnumerable<string> paths)
    {
        string[] additions = paths.ToArray();
        if (additions.Length == 0) return;
        BatchInputs.Text = string.Join(Environment.NewLine, new[] { BatchInputs.Text.TrimEnd() }
            .Concat(additions).Where(path => path.Length > 0));
        // WinUI scrolls to the caret only while the text box has focus.
        BatchInputs.Focus(FocusState.Programmatic);
        BatchInputs.Select(BatchInputs.Text.Length, 0);
    }

    private async void AddBatchFiles(object sender, RoutedEventArgs e)
    {
        try
        {
            var picker = new FileOpenPicker(AppWindow.Id);
            picker.FileTypeFilter.Add(".cdla");
            if (BatchAction != "batch-archive") picker.FileTypeFilter.Add(".cdlas");
            var files = await picker.PickMultipleFilesAsync();
            if (files != null) AppendInputs(files.Select(file => file.Path));
        }
        catch (Exception error) { ShowError(error.Message); }
    }

    private async void AddBatchFolders(object sender, RoutedEventArgs e)
    {
        try
        {
            var folders = await new FolderPicker(AppWindow.Id).PickMultipleFoldersAsync();
            if (folders != null) AppendInputs(folders.Select(folder => folder.Path));
        }
        catch (Exception error) { ShowError(error.Message); }
    }
}
