using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.Windows.Storage.Pickers;

namespace CompactDiscArchive;

public sealed partial class MainWindow
{
    // Keep insertion order separate from the preview. A later ambiguous
    // addition must be able to restore the entire original sequence.
    private readonly List<string> bundlePaths = new();
    private bool CreatingSet => action == "archive" && bundlePaths.Count > 1;
    private string ArchiveDestinationHeader => CreatingSet ? "Destination File (.cdlas)" : "Destination File (.cdla)";
    private int[] displayedOrder = [];
    private int SelectedInput => DiscList.SelectedIndex < 0 ? -1 : displayedOrder[DiscList.SelectedIndex];

    private void UpdateDiscNumber(string value)
    {
        bool available = (action is "verify" or "extract")
            && Source.Text.Trim().EndsWith(".cdlas", StringComparison.OrdinalIgnoreCase);
        DiscNumber.Visibility = ShowWhen(available);
        DiscNumber.Text = available ? value : "";
    }

    private int? SelectedDisc()
    {
        if (DiscNumber.Visibility != Visibility.Visible || string.IsNullOrWhiteSpace(DiscNumber.Text))
            return null;
        if (!int.TryParse(DiscNumber.Text, out int number) || number < 1)
            throw new ArgumentException("Enter a disc number starting at 1, or leave blank for the whole set.");
        return number;
    }

    private async void BrowseDiscFolder(object sender, RoutedEventArgs e)
    {
        try
        {
            var folders = await new FolderPicker(AppWindow.Id).PickMultipleFoldersAsync();
            if (folders != null && folders.Count > 0) AddDiscs(folders.Select(folder => folder.Path));
        }
        catch (Exception error) { ShowError(error.Message); }
    }

    internal FileOpenPicker CreateDiscPicker()
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        foreach (string extension in new[] { ".cdla", ".cue", ".bin" })
            picker.FileTypeFilter.Add(extension);
        return picker;
    }

    private async void BrowseDiscs(object sender, RoutedEventArgs e)
    {
        try
        {
            var files = await CreateDiscPicker().PickMultipleFilesAsync();
            if (files == null || files.Count == 0) return;
            AddDiscFiles(files.Select(file => file.Path));
        }
        catch (Exception error) { ShowError(error.Message); }
    }

    internal void AddDiscFiles(IEnumerable<string> files)
    {
        // A multi-track BIN/CUE selection represents one complete disc folder.
        var paths = new List<string>();
        var folders = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (string file in files)
        {
            switch (Path.GetExtension(file).ToLowerInvariant())
            {
                case ".cdla":
                    paths.Add(file);
                    break;
                case ".cue":
                case ".bin":
                    string folder = Path.GetDirectoryName(file);
                    if (folders.Add(folder)) paths.Add(folder);
                    break;
                default:
                    throw new ArgumentException("Choose a .cdla, .cue or .bin file, or select Add > Folders.");
            }
        }
        AddDiscs(paths);
    }

    internal void AddDiscs(IEnumerable<string> paths)
    {
        bundlePaths.AddRange(paths);
        RefreshDiscs(bundlePaths.Count - 1);
    }

    private void OrderModeChanged(object sender, RoutedEventArgs e) => RefreshDiscs(SelectedInput);

    private void RefreshDiscs(int selected, Result saved = null)
    {
        Status.IsOpen = false;
        OrderControls.Visibility = OrderMessage.Visibility = MoveUp.Visibility = MoveDown.Visibility = ShowWhen(CreatingSet);
        OrderWarning.Visibility = Visibility.Collapsed;
        Start.Content = CreatingSet ? "Bundle" : "Archive";
        Output.Header = ArchiveDestinationHeader;
        string oldExtension = CreatingSet ? ".cdla" : ".cdlas";
        if (Output.Text.EndsWith(oldExtension, StringComparison.OrdinalIgnoreCase))
            Output.Text = Path.ChangeExtension(Output.Text, CreatingSet ? ".cdlas" : ".cdla");
        DiscList.Items.Clear();
        displayedOrder = Enumerable.Range(0, bundlePaths.Count).ToArray();
        OrderNote.Inlines.Clear();
        if (saved != null)
        {
            displayedOrder = saved.order;
            OrderNote.Text = "Saved disc order. " + saved.order_note;
        }
        else if (KeepInputOrder.IsChecked == true)
            OrderNote.Text = "Discs will be saved in the order shown.";
        else if (bundlePaths.Count < 2)
            OrderNote.Text = "Disc numbers are detected automatically. Verified Redump DAT entries take priority over names.";
        else
        {
            var preview = Bridge.Run(new Request { action = "preview-order", archives = bundlePaths.ToArray() },
                delegate { return 0; });
            if (preview.Code != 0)
                OrderNote.Text = preview.message;
            else
            {
                displayedOrder = preview.order;
                const string priority = "Verified Redump DAT entries take priority.";
                string warning = preview.order_note switch
                {
                    "Duplicate disc numbers. Kept the supplied order." => "Duplicate disc numbers.",
                    "Disc numbers are missing or ambiguous. Kept the supplied order." => "Missing or unclear disc numbers.",
                    _ => null
                };
                if (warning != null)
                {
                    OrderWarning.Visibility = Visibility.Visible;
                    OrderNote.Inlines.Add(new Run { Text = warning, FontWeight = Microsoft.UI.Text.FontWeights.Bold });
                    OrderNote.Inlines.Add(new Run { Text = $" Preview uses input order. {priority}" });
                }
                else
                {
                    string note = preview.order_note == "Sorted by disc numbers in folder and archive names."
                        ? "Preview sorted by disc number." : preview.order_note;
                    OrderNote.Text = $"{note} {priority}";
                }
            }
        }
        for (int i = 0; i < bundlePaths.Count; i++)
        {
            string path = Path.TrimEndingDirectorySeparator(bundlePaths[displayedOrder[i]]);
            string type = Directory.Exists(path) ? "  (folder)" : "";
            DiscList.Items.Add($"{i + 1}.  {Path.GetFileName(path)}{type}");
        }
        DiscList.SelectedIndex = Array.IndexOf(displayedOrder, selected);
        if (selected >= 0) DiscList.ScrollIntoView(DiscList.SelectedItem);
    }

    private void DiscSelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        int index = DiscList.SelectedIndex;
        MoveUp.IsEnabled = index > 0;
        MoveDown.IsEnabled = index >= 0 && index + 1 < bundlePaths.Count;
        Remove.IsEnabled = index >= 0;
        SelectedPath.Text = index >= 0 ? bundlePaths[SelectedInput] : "";
    }

    internal void MoveDisc(int direction)
    {
        int index = DiscList.SelectedIndex;
        int next = index + direction;
        if (index < 0 || next < 0 || next >= bundlePaths.Count) return;
        if (KeepInputOrder.IsChecked != true)
        {
            var visible = displayedOrder.Select(i => bundlePaths[i]).ToArray();
            bundlePaths.Clear();
            bundlePaths.AddRange(visible);
            KeepInputOrder.IsChecked = true;
        }
        (bundlePaths[index], bundlePaths[next]) = (bundlePaths[next], bundlePaths[index]);
        RefreshDiscs(next);
    }

    private void MoveDiscUp(object sender, RoutedEventArgs e) => MoveDisc(-1);
    private void MoveDiscDown(object sender, RoutedEventArgs e) => MoveDisc(1);

    internal void RemoveDisc(object sender, RoutedEventArgs e)
    {
        int index = DiscList.SelectedIndex;
        if (index < 0) return;
        int removed = SelectedInput;
        bundlePaths.RemoveAt(removed);
        if (bundlePaths.Count < 2) KeepInputOrder.IsChecked = false;
        RefreshDiscs(Math.Min(removed, bundlePaths.Count - 1));
    }
}
