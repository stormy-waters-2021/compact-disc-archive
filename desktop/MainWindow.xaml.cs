using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.Windows.Storage.Pickers;

namespace CompactDiscArchive;

public sealed partial class MainWindow : Window
{
    private sealed record Draft(string Source, string Output, string ProtectionFile, string Dat, int Preset, bool SkipDatCheck, int ProtectionLevel, string DiscNumber);
    private readonly Dictionary<string, Draft> drafts = new();
    private string action;
    private bool busy;
    private volatile bool cancel;

    private string discProgress = "";
    private string itemProgress = "";

    private void FitInitialWindow(object sender, RoutedEventArgs args)
    {
        Root.Loaded -= FitInitialWindow;
        if (AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Restored }) return;

        // Allow room for the two-disc controls and the Archive button at the current display scale.
        var work = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Nearest).WorkArea;
        int targetHeight = (int)Math.Ceiling(840 * Root.XamlRoot.RasterizationScale);
        int height = Math.Min(work.Height, Math.Max(AppWindow.Size.Height, targetHeight));
        int width = Math.Min(work.Width, AppWindow.Size.Width);
        int x = Math.Clamp(AppWindow.Position.X, work.X, work.X + work.Width - width);
        int y = Math.Clamp(AppWindow.Position.Y, work.Y, work.Y + work.Height - height);
        AppWindow.MoveAndResize(new Windows.Graphics.RectInt32(x, y, width, height));
    }

    public MainWindow() : this(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "Compact Disc Archive", "theme.txt")) { }

    internal MainWindow(string themePath)
    {
        InitializeComponent();
        AppVersion.Text = $"Version {typeof(App).Assembly.GetName().Version.ToString(3)} (x64)";
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitle);
        Root.Loaded += FitInitialWindow;
        AppWindow.Closing += (_, args) => {
            args.Cancel = busy;
            if (busy) StageLabel.Text = "Wait for the operation to finish before closing.";
        };
        InitializeAppearance(themePath);
        BatchMode.SelectionChanged += (_, _) => ConfigureBatch();
        BatchInputs.TextChanging += (_, _) => {
            int count = BatchLines().Length;
            BatchCount.Text = count == 1 ? "1 input" : $"{count} inputs";
            Status.IsOpen = false;
        };
        ProtectionTabs.SelectedItem = ProtectionTabs.Items[0];
        ProtectionTabs.SelectionChanged += (_, _) => {
            if (Navigation.SelectedItem is NavigationViewItem { Tag: "protection" } item)
                Configure(item);
        };
        Navigation.SelectionChanged += (_, args) => Configure(args.SelectedItem as NavigationViewItem);
        ProtectionLevel.SelectionChanged += (_, _) => Status.IsOpen = false;
        foreach (var field in new[] { Source, Output, ProtectionFile, Dat })
            // TextChanged can arrive after a fast verification has already finished.
            field.TextChanging += (_, _) => Status.IsOpen = false;
        Source.TextChanging += (_, _) => UpdateDiscNumber("");
        DiscNumber.TextChanging += (_, _) => Status.IsOpen = false;
        Preset.SelectionChanged += (_, _) => Status.IsOpen = false;
        SkipDatCheck.Click += (_, _) => {
            DatRow.IsEnabled = SkipDatCheck.IsChecked != true;
            Status.IsOpen = false;
        };
        Navigation.SelectedItem = Navigation.MenuItems[0];
    }

    internal static ElementTheme ReadTheme(string path)
    {
        try
        {
            if (File.Exists(path))
                return File.ReadAllText(path) switch {
                    "Light" => ElementTheme.Light,
                    "Dark" => ElementTheme.Dark,
                    _ => ElementTheme.Default
                };
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException)
        {
            // A preference file should never prevent startup.
        }
        return ElementTheme.Default;
    }

    private void InitializeAppearance(string path)
    {
        Root.RequestedTheme = ReadTheme(path);
        Appearance.SelectedIndex = (int)Root.RequestedTheme;
        Appearance.SelectionChanged += (_, _) => {
            if (Appearance.SelectedIndex < 0) return;
            Root.RequestedTheme = (ElementTheme)Appearance.SelectedIndex;
            Status.IsOpen = false;
            try
            {
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                File.WriteAllText(path, Root.RequestedTheme.ToString());
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException)
            {
                ShowError("Appearance changed for this session only. " + error.Message);
            }
        };
    }

    private void Configure(NavigationViewItem item)
    {
        if (item == null) return;
        if (action != null && action != "settings")
            drafts[action] = new(Source.Text, Output.Text, ProtectionFile.Text, Dat.Text,
                Preset.SelectedIndex, SkipDatCheck.IsChecked == true, ProtectionLevel.SelectedIndex, DiscNumber.Text);
        bool protection = (string)item.Tag == "protection";
        bool switchingTabs = protection && action is "protect" or "check-protection";
        ProtectionTabs.Visibility = ShowWhen(protection);
        action = protection ? (string)ProtectionTabs.SelectedItem.Tag : (string)item.Tag;
        bool settings = action == "settings";
        BatchPanel.Visibility = ShowWhen(action == "batch");
        Appearance.Visibility = About.Visibility = ShowWhen(settings);
        AccuracyWarning.Visibility = ShowWhen(action == "verify");
        Fields.Visibility = Start.Visibility = ShowWhen(!settings);
        Status.IsOpen = false;
        if (settings)
        {
            Heading.Text = "Settings";
            Hint.Text = "Choose a theme or check the app version.";
            return;
        }
        (Heading.Text, Hint.Text) = action switch {
            "archive" => ("Archive Discs", "One disc creates a .cdla archive. Two or more create a .cdlas set. Every disc is compressed with the selected preset, including existing archives."),
            "verify" => ("Verify Archive", "Verify one disc or every disc in a set against stored SHA-256 checksums. You can also check the files against a local Redump DAT."),
            "extract" => ("Extract Original Files", "Restore a single disc directly into the destination or a whole set into separate disc folders. You’ll be asked before existing files are replaced."),
            "protect" => ("Protection", "Create a separate protection file to help repair a damaged archive."),
            "check-protection" => ("Protection", "Verify the archive and confirm that its protection file matches. Both files remain unchanged."),
            "recover" => ("Recover Archive", "Repair a damaged disc or set using its matching protection file. A new copy is verified and saved, leaving the original unchanged."),
            _ => ("Analyze Disc Image", "Select a .cue or .bin file. Analyze reads its entire folder to examine tracks and sectors without changing any files.")
        };
        Start.Content = protection ? ProtectionTabs.SelectedItem.Text : CreatingSet ? "Bundle" : item.Content;
        BundlePanel.Visibility = ShowWhen(action == "archive");
        SourceRow.Visibility = ShowWhen(action is not ("archive" or "batch"));
        Source.Header = action == "analyze" ? "Disc Image File (.cue or .bin)" : "Archive File (.cdla or .cdlas)";
        Output.Header = action switch {
            "extract" => "Destination Folder",
            "protect" => "New Protection File (.cdlap)",
            "recover" => "Recovered Archive File (.cdla or .cdlas)",
            _ => ArchiveDestinationHeader
        };
        ProtectionFileRow.Visibility = ShowWhen(action is "recover" or "check-protection");
        OutputRow.Visibility = ShowWhen(action is "extract" or "recover" or "archive" or "protect");
        ParityOptions.Visibility = ShowWhen(action == "protect");
        Preset.Visibility = ShowWhen(action == "archive");
        SkipDatCheck.Visibility = ShowWhen(action is "verify" or "extract" or "check-protection" or "recover");
        DatRow.Visibility = ShowWhen(action != "analyze");
        Dat.Header = action is "archive" or "protect" ? "Redump DAT (Required)" : "Redump DAT";
        var draft = drafts.GetValueOrDefault(action);
        // Both tabs use the current archive and DAT, with separate paths for creating and checking.
        if (!switchingTabs)
        {
            Source.Text = draft?.Source ?? "";
            if (draft != null) Dat.Text = draft.Dat;
        }
        UpdateDiscNumber(draft?.DiscNumber ?? "");
        Output.Text = draft?.Output ?? "";
        ProtectionFile.Text = draft?.ProtectionFile ?? "";
        Preset.SelectedIndex = draft?.Preset ?? 1;
        ProtectionLevel.SelectedIndex = draft?.ProtectionLevel ?? 0;
        SkipDatCheck.IsChecked = draft?.SkipDatCheck ?? false;
        DatRow.IsEnabled = SkipDatCheck.IsChecked != true;
        if (action == "batch") ConfigureBatch();
        Status.IsOpen = false;
    }

    private static Visibility ShowWhen(bool show) => show ? Visibility.Visible : Visibility.Collapsed;

    private async Task Browse(TextBox field, params string[] types)
    {
        try
        {
            string path;
            if (types.Length == 0)
            {
                var picker = new FolderPicker(AppWindow.Id);
                path = (await picker.PickSingleFolderAsync())?.Path;
            }
            else
            {
                var picker = new FileOpenPicker(AppWindow.Id);
                foreach (var type in types) picker.FileTypeFilter.Add(type);
                path = (await picker.PickSingleFileAsync())?.Path;
            }
            if (path == null) return;
            field.Text = path;
        }
        catch (Exception error) { ShowError(error.Message); }
    }

    internal string[] InputFileTypes => action == "analyze" ? [".cue", ".bin"] : [".cdla", ".cdlas"];

    private async void BrowseInput(object sender, RoutedEventArgs e) =>
        await Browse(Source, InputFileTypes);

    private string InputPath()
    {
        if (action == "archive") return CreatingSet ? null : bundlePaths[0];
        string path = PathFor(Source);
        if (action != "analyze") return path ?? throw new ArgumentException("Choose an Archive.");

        if (path == null || !InputFileTypes.Contains(Path.GetExtension(path), StringComparer.OrdinalIgnoreCase)
            || !File.Exists(path))
            throw new ArgumentException("Choose an existing .cue or .bin file.");
        // The analyzer needs the whole disc, including other tracks and sidecars.
        return Path.GetDirectoryName(path);
    }

    private string SuggestedName()
    {
        if (!string.IsNullOrWhiteSpace(Output.Text))
            return Path.GetFileNameWithoutExtension(Output.Text);
        if (action == "recover") return "Recovered";
        if (CreatingSet) return "Disc Set";
        if (action == "archive" && bundlePaths.Count == 1)
        {
            string source = Path.TrimEndingDirectorySeparator(bundlePaths[0]);
            return File.Exists(source) ? Path.GetFileNameWithoutExtension(source) + " (copy)" : Path.GetFileName(source);
        }
        string name = Path.GetFileName(Path.TrimEndingDirectorySeparator(Source.Text));
        if (action == "protect") name = Path.GetFileNameWithoutExtension(name);
        return string.IsNullOrWhiteSpace(name) ? "Disc" : name;
    }

    internal FileSavePicker CreateArchivePicker()
    {
        // SDK 2 returns a path without creating an empty file before Rust verifies it.
        bool protect = action == "protect";
        bool set = CreatingSet || action == "recover" && Source.Text.Trim().EndsWith(".cdlas", StringComparison.OrdinalIgnoreCase);
        string extension = protect ? ".cdlap" : set ? ".cdlas" : ".cdla";
        var picker = new FileSavePicker(AppWindow.Id) {
            SuggestedFileName = SuggestedName(),
            DefaultFileExtension = extension,
            ShowOverwritePrompt = false
        };
        string type = protect ? "Protection File" : set ? "Compact Disc Lossless Archive Set" : "Compact Disc Lossless Archive";
        picker.FileTypeChoices.Add($"{type} (*{extension})", new[] { extension });
        return picker;
    }

    private async void BrowseOutput(object sender, RoutedEventArgs e)
    {
        if (action is "extract" or "batch")
        {
            await Browse(Output);
            return;
        }
        try
        {
            var selected = await CreateArchivePicker().PickSaveFileAsync();
            if (selected == null) return;
            if ((action != "archive" || CreatingSet) && Path.Exists(selected.Path))
                throw new IOException($"Output already exists at {selected.Path}. Choose a different name.");
            Output.Text = selected.Path;
        }
        catch (Exception error) { ShowError(error.Message); }
    }

    private async void BrowseProtectionFile(object sender, RoutedEventArgs e) => await Browse(ProtectionFile, ".cdlap");
    private async void BrowseDat(object sender, RoutedEventArgs e) => await Browse(Dat, ".dat", ".xml");

    internal void ShowReport(Result result, string operation)
    {
        Report.Inlines.Clear();
        string text = result.Describe(operation);
        string warning = result.skip_dat_check ? Result.DatSkipped : result.replaced ? Result.RecreateRecovery : null;
        if (result.Code != 0 || warning == null)
        {
            Report.Text = text;
            return;
        }

        // Each disc in a set has its own verification result.
        string[] parts = text.Split(warning, result.skip_dat_check ? int.MaxValue : 2);
        Report.Inlines.Add(new Run { Text = parts[0] });
        foreach (string part in parts[1..])
        {
            Report.Inlines.Add(new Run { Text = warning, FontWeight = Microsoft.UI.Text.FontWeights.Bold });
            if (part.Length > 0) Report.Inlines.Add(new Run { Text = part });
        }
    }

    private void ShowError(string message)
    {
        Status.Severity = InfoBarSeverity.Error;
        Status.Title = "Operation Failed";
        Status.Message = "";
        Report.Visibility = Visibility.Visible;
        Report.Text = message;
        Status.IsOpen = true;
    }

    private void CancelClicked(object sender, RoutedEventArgs e) => RequestCancellation();

    internal void RequestCancellation()
    {
        cancel = true;
        Cancel.IsEnabled = false;
        ShowActivity("Cancellation Requested…");
    }

    private static string PathFor(TextBox field) =>
        string.IsNullOrWhiteSpace(field.Text) ? null : Path.GetFullPath(field.Text);

    private async void StartClicked(object sender, RoutedEventArgs e) => await Run();

    private static StackPanel ExtractionPrompt(string folder, string[] names)
    {
        var content = new StackPanel { Spacing = 12 };
        content.Children.Add(new TextBlock {
            Text = $"These files already exist in {folder}. Replace them with the verified copies? Other files will be kept.",
            TextWrapping = TextWrapping.Wrap
        });
        content.Children.Add(new ScrollViewer {
            MaxHeight = 200,
            Content = new TextBlock { Text = string.Join("\n", names), TextWrapping = TextWrapping.Wrap }
        });
        return content;
    }

    internal async Task Run(Func<ContentDialog, Task<ContentDialogResult>> showDialog = null)
    {
        Task<bool> ConfirmArchive(string path, bool batch)
        {
            string prompt = $"The current archive will be replaced only after the new one passes verification.\n\n{path}\n\nIf you use a protection file (.cdlap), recreate it after replacement. The old file may no longer match.";
            if (batch) prompt += "\n\nCancel stops the batch and keeps completed archives.";
            return ConfirmReplacement("Replace existing archive?", prompt);
        }

        async Task<bool> ConfirmReplacement(string title, object content)
        {
            var dialog = new ContentDialog {
                XamlRoot = Navigation.XamlRoot,
                Title = title,
                Content = content,
                PrimaryButtonText = "Replace",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close
            };
            var result = showDialog == null ? await dialog.ShowAsync() : await showDialog(dialog);
            return result == ContentDialogResult.Primary;
        }

        if (busy || action == "settings") return;
        busy = true;
        cancel = false;
        discProgress = "";
        itemProgress = "";
        ProtectionTabs.IsEnabled = Fields.IsEnabled = Start.IsEnabled = false;
        SettingsItem.IsEnabled = false;
        foreach (NavigationViewItemBase item in Navigation.MenuItems) item.IsEnabled = false;
        Cancel.Visibility = Visibility.Visible;
        Cancel.IsEnabled = true;
        Status.IsOpen = false;
        try
        {
            bool skipDatCheck = SkipDatCheck.IsChecked == true;
            if (action == "archive" && bundlePaths.Count == 0)
                throw new ArgumentException("Add at least one disc.");
            var request = new Request {
                action = action == "batch" ? BatchAction : CreatingSet ? "bundle" : action,
                input = action == "batch" ? null : InputPath(),
                output = OutputRow.Visibility == Visibility.Visible ? PathFor(Output) : null,
                archives = action == "batch" ? BatchPaths() : CreatingSet ? bundlePaths.ToArray() : null,
                keep_input_order = CreatingSet && KeepInputOrder.IsChecked == true,
                disc = SelectedDisc(),
                skip_dat_check = skipDatCheck, dat = skipDatCheck || action == "analyze" ? null : PathFor(Dat),
                double_parity = action == "protect" && ProtectionLevel.SelectedIndex == 1,
                protection_file = PathFor(ProtectionFile), preset = (string)Preset.SelectedItem
            };
            if (request.action == "archive" && request.dat != null && File.Exists(request.output))
            {
                if (string.Equals(Path.GetFullPath(request.input), Path.GetFullPath(request.output), StringComparison.OrdinalIgnoreCase))
                    throw new ArgumentException("Choose an output different from the input archive.");
                if (!await ConfirmArchive(request.output, false)) return;
                request.overwrite = true;
            }
            ShowActivity(action == "analyze" ? "Analyzing disc image…" : "Working…");
            Activity.Visibility = Visibility.Visible;
            var queue = DispatcherQueue;
            // Keep the worker paused while the UI awaits a replacement decision.
            bool ConfirmFiles(string[] names)
            {
                var decision = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
                if (!queue.TryEnqueue(async () => {
                    try
                    {
                        if (request.action == "batch-archive")
                        {
                            decision.SetResult(!cancel && await ConfirmArchive(names[0], true));
                            return;
                        }
                        string title = names.Length == 1 ? "Replace existing file?" : $"Replace {names.Length} existing files?";
                        decision.SetResult(await ConfirmReplacement(title, ExtractionPrompt(request.output, names)));
                    }
                    catch (Exception error) { decision.SetException(error); }
                })) return false;
                return decision.Task.GetAwaiter().GetResult();
            }
            // Filter on the worker before allocating a dispatcher callback. Rust still
            // polls for cancellation on every block, even between visual updates.
            var updates = new ProgressUpdates();
            void QueueProgress(Bridge.Stage stage, ulong done, ulong total)
            {
                queue.TryEnqueue(() => {
                    if (busy && !cancel) ShowProgress(stage, done, total);
                });
            }
            var result = await Task.Run(() => Bridge.Run(request, (stage, done, total) => {
                // Analysis polls regularly without a byte total. Keep the spinner running.
                if (request.action == "analyze") return cancel ? 1 : 0;
                if (stage == Bridge.Stage.Publishing)
                {
                    // Observe any pending click and disable Cancel before Rust publishes files.
                    var ready = new TaskCompletionSource<int>(TaskCreationOptions.RunContinuationsAsynchronously);
                    if (!queue.TryEnqueue(() => {
                        Cancel.IsEnabled = false;
                        if (!cancel) ShowActivity(request.action switch {
                            "bundle" => "Saving set…",
                            "extract" or "batch-extract" => "Finishing extraction…",
                            "protect" => "Saving protection file…",
                            "recover" => "Saving recovered archive…",
                            _ => "Saving archive…"
                        });
                        ready.SetResult(cancel ? 1 : 0);
                    })) return 1;
                    return ready.Task.GetAwaiter().GetResult();
                }
                if (updates.ShouldShow(stage, done, total, Environment.TickCount64))
                    QueueProgress(stage, done, total);
                return cancel ? 1 : 0;
            }, ConfirmFiles));
            // A click can arrive after the last poll while the report is returning to the UI.
            if (request.action == "analyze" && cancel && result.Code == 0)
                result = new Result { Code = 2, message = "Analysis cancelled." };
            Status.Message = "";
            Status.Severity = result.Code switch {
                0 => InfoBarSeverity.Success, 2 => InfoBarSeverity.Informational, _ => InfoBarSeverity.Error
            };
            Status.Title = result.Code switch {
                2 => "Cancelled",
                0 => request.action switch {
                    "batch-archive" or "batch-verify" or "batch-extract" => "Batch Complete",
                    "archive" => result.replaced ? "Archive Replaced and Verified" : "Archive created and verified",
                    "bundle" => "Set Created and Verified",
                    "verify" => "Archive Verified",
                    "extract" => "Files Restored and Verified",
                    "protect" => "Protection File Created",
                    "check-protection" => "Protection Verified",
                    "recover" => "Archive Recovered and Verified",
                    _ => "Analysis Complete"
                },
                _ => action == "batch" ? "Batch Error" : "Operation Failed"
            };
            if (CreatingSet && result.Code == 0)
                RefreshDiscs(SelectedInput, result);
            ShowReport(result, request.action);
            Status.IsOpen = true;
        }
        catch (Exception error) { ShowError(error.Message); }
        finally
        {
            busy = false;
            Spinner.IsActive = false;
            Cancel.Visibility = Activity.Visibility = Visibility.Collapsed;
            ProtectionTabs.IsEnabled = Fields.IsEnabled = Start.IsEnabled = true;
            SettingsItem.IsEnabled = true;
            foreach (NavigationViewItemBase item in Navigation.MenuItems) item.IsEnabled = true;
            if (action == "batch" && Status.IsOpen && Start.IsLoaded)
            {
                // Keep the retry button and the beginning of a long report together.
                Root.UpdateLayout();
                Start.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0.2 });
            }
        }
    }

    internal sealed class ProgressUpdates
    {
        private Bridge.Stage? lastStage;
        private ulong lastDone, lastTotal;
        private long lastUpdateMs;

        internal bool ShouldShow(Bridge.Stage stage, ulong done, ulong total, long nowMs)
        {
            // Consecutive items or discs can have the same stage, even after a failure.
            if (stage == lastStage && stage is not (Bridge.Stage.SelectingItem or Bridge.Stage.SelectingDisc)
                && total == lastTotal)
            {
                if (total == 0 || done == lastDone) return false;
                if (done != total && nowMs - lastUpdateMs < 100) return false;
            }
            lastStage = stage;
            lastDone = done;
            lastTotal = total;
            lastUpdateMs = nowMs;
            return true;
        }
    }

    private void ShowActivity(string label, ulong done = 0, ulong total = 0)
    {
        // The spinner and percentage share a fixed column so updates never resize the form.
        StageLabel.Text = itemProgress + label;
        Spinner.IsActive = total == 0;
        Progress.Visibility = ShowWhen(total != 0);
        Progress.Value = total == 0 ? 0 : (double)done / total;
        Percent.Text = total == 0 ? "" : $"{Math.Floor(Progress.Value * 100)}%";
    }

    private void ShowProgress(Bridge.Stage stage, ulong done, ulong total)
    {
        if (stage == Bridge.Stage.SelectingItem)
        {
            itemProgress = $"Item {done} of {total}  ·  ";
            discProgress = "";
            Cancel.IsEnabled = true;
            ShowActivity("Working…");
            return;
        }
        bool extracting = action == "extract" || (action == "batch" && BatchAction == "batch-extract");
        if (stage == Bridge.Stage.SelectingDisc)
        {
            discProgress = $"Disc {done} of {total}  ·  ";
            ShowActivity(discProgress + (extracting ? "Extracting files" : "Verifying archive"));
            return;
        }
        if (extracting)
        {
            ShowActivity(discProgress + (stage switch {
                Bridge.Stage.Decoding => "Extracting files",
                Bridge.Stage.Hashing => "Checking restored files against the original SHA-256 checksums",
                _ => "Checking files against the Redump DAT"
            }), done, total);
            return;
        }
        string label = stage switch {
            Bridge.Stage.CheckingHashes => "Checking stored SHA-256 hashes",
            Bridge.Stage.CheckingDat => "Checking files against the Redump DAT",
            Bridge.Stage.CopyingBlocks => "Copying disc blocks",
            Bridge.Stage.VerifyingSet => "Verifying bundled disc",
            Bridge.Stage.VerifyingArchive => "Verifying archive",
            Bridge.Stage.HashingArchive => "Calculating archive SHA-256",
            Bridge.Stage.ComputingParity => "Calculating parity",
            Bridge.Stage.CheckingProtection => "Checking protection file",
            Bridge.Stage.Rebuilding => "Rebuilding archive",
            Bridge.Stage.CheckingSource => "Checking original files against the Redump DAT",
            Bridge.Stage.Hashing => "Calculating original SHA-256 checksums",
            Bridge.Stage.Planning => "Analyzing disc layout",
            Bridge.Stage.Compressing => "Compressing files",
            Bridge.Stage.Decoding => "Decompressing archive",
            _ => "Checking decompressed files against the originals and Redump DAT"
        };
        string step = action == "archive" && !CreatingSet && stage != Bridge.Stage.VerifyingArchive ? $"Step {(uint)stage} of 6  ·  " : "";
        ShowActivity(discProgress + step + label, done, total);
    }
}
