using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using CompactDiscArchive;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;

internal static partial class Smoke
{
    static string WriteFixture(string directory, string name)
    {
        string path = Path.Combine(directory, name);
        using var source = typeof(Smoke).Assembly.GetManifestResourceStream("Smoke." + name)
            ?? throw new InvalidOperationException("Missing embedded test file " + name);
        using var output = new FileStream(path, FileMode.CreateNew);
        source.CopyTo(output);
        return path;
    }

    static void Check(bool passed, string message)
    {
        if (!passed) throw new Exception(message);
    }

    static Result Run(Request request, bool success = true)
    {
        Result result = Bridge.Run(request, delegate { return 0; });
        Check(result.Code == (success ? 0 : 1), request.action + " unexpected outcome: " + result.Describe(request.action));
        return result;
    }

    static async Task CancelOperation(MainWindow window, string action)
    {
        Task pending = window.Run();
        Check(!window.ProtectionTabs.IsEnabled, "protection tabs locked while busy");
        Check(window.Cancel.Visibility == Visibility.Visible && window.Cancel.IsEnabled, action + " Cancel button");
        window.RequestCancellation();
        await pending;
        Check(window.ProtectionTabs.IsEnabled, "protection tabs unlocked after cancellation");
        Check(window.Status.Title == "Cancelled", action + " cancellation: " + window.Report.Text);
    }

    static void CheckProgressUpdates()
    {
        var updates = new MainWindow.ProgressUpdates();
        const Bridge.Stage stage = Bridge.Stage.Compressing;
        Check(updates.ShouldShow(stage, 0, 0, 0), "initial progress");
        Check(!updates.ShouldShow(stage, 1, 0, 200), "unchanged spinner");
        Check(updates.ShouldShow(stage, 0, 1000, 201), "percentage becomes available");
        Check(!updates.ShouldShow(stage, 50, 1000, 300), "throttle within 100 ms");
        Check(updates.ShouldShow(stage, 60, 1000, 301), "show latest progress at 100 ms");
        Check(updates.ShouldShow(stage, 1000, 1000, 302), "show completion immediately");
        Check(!updates.ShouldShow(stage, 1000, 1000, 303), "skip duplicate completion");
        Check(updates.ShouldShow(Bridge.Stage.Decoding, 0, 1000, 304), "immediate stage change");
        foreach (var selection in new[] { Bridge.Stage.SelectingItem, Bridge.Stage.SelectingDisc })
        {
            Check(updates.ShouldShow(selection, 1, 3, 305), "first selection");
            Check(updates.ShouldShow(selection, 2, 3, 305), "consecutive selection");
        }
    }

    internal static async Task<int> RunTests()
    {
        CheckProgressUpdates();
        string root = Path.Combine(Path.GetTempPath(), "cda-\u5149\u76e4-" + Guid.NewGuid());
        Directory.CreateDirectory(root);
        try
        {
            string theme = Path.Combine(root, "theme.txt");
            var window = new MainWindow(theme);
            var menu = window.Navigation.MenuItems;
            Check(menu.Select(entry => entry is NavigationViewItemSeparator ? "|" : (string)((NavigationViewItem)entry).Tag)
                .SequenceEqual(new[] { "archive", "verify", "extract", "batch", "|", "protection", "recover", "|", "analyze" }),
                "navigation groups");
            var items = menu.OfType<NavigationViewItem>().ToDictionary(item => (string)item.Tag);
            Check(ReferenceEquals(window.Navigation.SelectedItem, items["archive"]) && (string)window.Output.Header == "Destination File (.cdla)",
                "Archive landing page");
            await window.Run();
            Check(window.Report.Text.Contains("Add at least one disc"), "empty disc list");
            window.Navigation.SelectedItem = items["verify"];
            Check(window.AccuracyWarning.Visibility == Visibility.Visible
                && window.AccuracyWarning.FontWeight.Weight == Microsoft.UI.Text.FontWeights.Bold.Weight,
                "bold Verify warning");
            window.Navigation.SelectedItem = window.Navigation.FooterMenuItems[0];
            Check(window.AccuracyWarning.Visibility == Visibility.Collapsed, "no Verify warning on Settings");
            Check(window.Appearance.Visibility == Visibility.Visible && window.Appearance.SelectedIndex == 0
                && window.Start.Visibility == Visibility.Collapsed, "settings defaults");
            Check(window.About.Visibility == Visibility.Visible &&
                window.AppVersion.Text == $"Version {typeof(App).Assembly.GetName().Version.ToString(3)} (x64)",
                "Settings shows the desktop version");
            foreach (var choice in new[] { ElementTheme.Dark, ElementTheme.Light, ElementTheme.Default })
            {
                window.Appearance.SelectedIndex = (int)choice;
                Check(((FrameworkElement)window.Content).RequestedTheme == choice &&
                    MainWindow.ReadTheme(theme) == choice, "appearance " + choice);
            }
            string archive = WriteFixture(root, "one.cdla");
            string dat = WriteFixture(root, "discs.dat");
            foreach (var item in items.Values)
            {
                window.Navigation.SelectedItem = item;
                Check(window.About.Visibility == Visibility.Collapsed, "About hidden on " + item.Content);
                Check((window.ProtectionTabs.Visibility == Visibility.Visible) == ((string)item.Tag == "protection")
                    && window.ParityOptions.Visibility == window.ProtectionTabs.Visibility,
                    "parity options visibility on " + item.Content);
                Check((window.AccuracyWarning.Visibility == Visibility.Visible) == ((string)item.Tag == "verify"),
                    "Verify warning visibility on " + item.Content);
            }
            window.Navigation.SelectedItem = items["verify"];
            window.Source.Text = archive;
            window.Dat.Text = dat;
            var task = window.Run();
            Check(!window.Start.IsEnabled, "busy state");
            await task;
            Check(window.Start.IsEnabled && window.Status.IsOpen && window.Report.Text.Contains("Disc 1"),
                "window report: " + window.Report.Text);
            window.Navigation.SelectedItem = items["archive"];
            window.AddDiscs(new[] { Path.Combine(root, "Disc 1") + Path.DirectorySeparatorChar });
            var picker = window.CreateArchivePicker();
            Check(picker.SuggestedFileName == "Disc 1" && picker.DefaultFileExtension == ".cdla"
                && picker.FileTypeChoices.ContainsKey("Compact Disc Lossless Archive (*.cdla)")
                && !picker.ShowOverwritePrompt, "archive picker defaults");
            window.Output.Text = Path.Combine(root, "My copy.cdla");
            window.Dat.Text = "";
            await window.Run();
            Check(window.Report.Text == "Choose a local Redump DAT file to create an archive."
                && window.SkipDatCheck.Visibility == Microsoft.UI.Xaml.Visibility.Collapsed
                && !File.Exists(window.Output.Text), "archive requires a local DAT");
            window.Preset.SelectedIndex = 2;
            window.Dat.Text = "Archive.dat";
            window.Navigation.SelectedItem = items["recover"];
            Check((string)window.Output.Header == "Recovered Archive File (.cdla or .cdlas)", "recovery output label");
            window.SkipDatCheck.IsChecked = true;
            window.ProtectionFile.Text = "copy.cdlap";
            window.Navigation.SelectedItem = items["verify"];
            Check(window.Source.Text == archive && window.Dat.Text == dat && window.SkipDatCheck.IsChecked == false,
                "verify draft");
            window.Navigation.SelectedItem = items["archive"];
            Check(window.CreateArchivePicker().SuggestedFileName == "My copy" && window.DiscList.Items.Count == 1
                && window.Preset.SelectedIndex == 2 && window.Dat.Text == "Archive.dat"
                && window.SkipDatCheck.IsChecked == false && !window.Status.IsOpen, "archive draft");
            window.Navigation.SelectedItem = items["recover"];
            Check(window.SkipDatCheck.IsChecked == true && window.ProtectionFile.Text == "copy.cdlap", "recover draft");
            var verify = new Request { action = "verify", input = archive, dat = dat };
            Result report = Run(verify);
            Check(report.files == 3 && report.covered == 3 && report.release == "Disc 1", "DAT match");
            ulong decoded = 0;
            Result cancelled = Bridge.Run(verify, delegate(Bridge.Stage stage, ulong done, ulong total) {
                decoded = done;
                return done > 0 ? 1 : 0;
            });
            Check(cancelled.Code == 2 && decoded == 7116, "cancel after decoding");
            foreach (var stop in new[] { Bridge.Stage.CheckingHashes, Bridge.Stage.CheckingDat })
            {
                Result stopped = Bridge.Run(verify, (stage, done, total) => stage == stop ? 1 : 0);
                Check(stopped.Code == 2, $"cancel Verify at {stop}");
            }
            string set = WriteFixture(root, "pair.cdlas");
            window.Navigation.SelectedItem = items["verify"];
            Check((string)window.Source.Header == "Archive File (.cdla or .cdlas)", "Verify accepts sets");
            window.Source.Text = set;
            window.Dat.Text = dat;
            await CancelOperation(window, "Verify");
            await window.Run();
            Check(window.Report.Text.Contains("Disc 1 of 2") && window.Report.Text.Contains("Disc 2 of 2")
                && window.Report.Text.Contains("entry for Disc 2."), window.Report.Text);
            var verifySet = new Request { action = "verify", input = set, dat = dat };
            Result stoppedSet = Bridge.Run(verifySet, (stage, done, total) =>
                stage == Bridge.Stage.SelectingDisc && done == 2 && total == 2 ? 1 : 0);
            Check(stoppedSet.Code == 2 && stoppedSet.discs == null, "cancel before second disc");
            verifySet.dat = Path.Combine(root, "wrong.dat");
            File.WriteAllText(verifySet.dat, File.ReadAllText(dat).Replace("Disc 2", "Other release"));
            Check(Run(verifySet, false).message.Contains("Checking disc 2"), "second disc error");
            window.SkipDatCheck.IsChecked = true;
            await window.Run();
            Check(window.Report.Text.Contains("Disc 2 of 2") && window.Report.Inlines.OfType<Run>().Count(run =>
                run.Text == Result.DatSkipped && run.FontWeight.Weight == Microsoft.UI.Text.FontWeights.Bold.Weight) == 2,
                "verify set without DAT");
            window.ShowReport(new Result { replaced = true, files = 1, covered = 1, unlisted = [] }, "archive");
            Check(window.Report.Inlines.OfType<Run>().Any(run => run.Text == Result.RecreateRecovery &&
                run.FontWeight.Weight == Microsoft.UI.Text.FontWeights.Bold.Weight), "emphasize protection file reminder");
            verify.dat = Path.Combine(root, "missing.dat");
            Run(verify, false);
            verify.dat = null;
            Check(Run(verify, false).message.Contains(((string)window.SkipDatCheck.Content).Split(" (")[0]), "DAT guidance");
            verify.skip_dat_check = true;
            Check(Run(verify).Describe("verify").Contains("Redump DAT check skipped."), "hash-only verification");

            string setFolder = Path.Combine(root, "restored-set");
            window.Navigation.SelectedItem = items["extract"];
            window.Source.Text = set;
            window.Output.Text = setFolder;
            window.Dat.Text = dat;
            window.SkipDatCheck.IsChecked = false;
            var extractSet = new Request { action = "extract", input = set, output = setFolder, dat = dat };
            var cancelledSet = Bridge.Run(extractSet, (stage, done, total) =>
                stage == Bridge.Stage.SelectingDisc && done == 2 ? 1 : 0);
            Check(cancelledSet.Code == 2 && !Directory.Exists(setFolder), "discard staged first disc");
            await window.Run();
            Check(window.Report.Text.Contains("Disc 2 of 2") && File.Exists(Path.Combine(setFolder, "discs.m3u"))
                && File.Exists(Path.Combine(setFolder, "disc-01", "disc.bin"))
                && File.Exists(Path.Combine(setFolder, "disc-02", "disc.bin")), "extract set: " + window.Report.Text);
            Check(window.DiscNumber.Visibility == Visibility.Visible && window.DiscNumber.Text == "", "all discs by default");
            window.DiscNumber.Text = "2";
            window.Output.Text = Path.Combine(root, "selected");
            await window.Run();
            Check(window.Report.Text.StartsWith("Disc 2") && Directory.GetFiles(window.Output.Text).Length == 3
                && File.ReadAllBytes(Path.Combine(window.Output.Text, "disc.bin")).SequenceEqual(
                    File.ReadAllBytes(Path.Combine(setFolder, "disc-02", "disc.bin"))), "extract only disc 2");
            string second = Path.Combine(root, "second.cdla");
            Run(new Request { action = "archive", input = window.Output.Text, output = second, dat = dat });
            window.Navigation.SelectedItem = items["archive"];
            window.RemoveDisc(null, null);
            window.AddDiscFiles(new[] { archive, second });
            Check(window.OrderWarning.Visibility == Visibility.Visible &&
                window.OrderNote.Inlines[0].FontWeight.Weight == Microsoft.UI.Text.FontWeights.Bold.Weight &&
                window.OrderNote.Text == "Missing or unclear disc numbers. Preview uses input order. Verified Redump DAT entries take priority.",
                "unnumbered disc preview");
            Check(window.Output.Text.EndsWith("My copy.cdlas") && (string)window.Output.Header == "Destination File (.cdlas)",
                "switch to set output");
            Check(window.SkipDatCheck.Visibility == Visibility.Collapsed && window.BundlePanel.Visibility == Visibility.Visible
                && window.CreateArchivePicker().DefaultFileExtension == ".cdlas", "bundle controls");
            window.MoveDisc(-1);
            Check(window.KeepInputOrder.IsChecked == true, "moving a disc preserves manual order");
            Check(window.DiscList.SelectedIndex == 0 && window.DiscList.Items[0].ToString().Contains("second.cdla"),
                "move disc up");
            window.MoveDisc(1);
            Check(window.DiscList.SelectedIndex == 1 && window.DiscList.Items[1].ToString().Contains("second.cdla"),
                "move disc down");
            window.RemoveDisc(null, null);
            Check(window.Output.Text.EndsWith("My copy.cdla"), "switch to single output");
            Check((string)window.Start.Content == "Archive", "single disc action");
            window.Dat.Text = dat;
            window.Output.Text = archive;
            await window.Run();
            Check(window.Report.Text.Contains("different from the input"), "protect source CDLA");
            window.Output.Text = Path.Combine(root, "bundle.cdla");
            await window.Run();
            Check(File.Exists(window.Output.Text), "recompress single CDLA");
            window.AddDiscs(new[] { second });
            Check((string)window.Start.Content == "Bundle", "multi-disc action");
            window.MoveDisc(-1);
            window.Dat.Text = "";
            await window.Run();
            Check(window.Report.Text.Contains("Choose a local Redump DAT") && !File.Exists(window.Output.Text), "set requires DAT");
            window.Dat.Text = dat;
            await CancelOperation(window, "Bundle");
            string bundled = window.Output.Text;
            Check(!File.Exists(bundled), "cancelled bundle");
            var bundle = new Request { action = "bundle", archives = new[] { second, archive }, dat = dat, output = bundled };
            foreach (var stop in new[] { Bridge.Stage.CopyingBlocks, Bridge.Stage.VerifyingSet, Bridge.Stage.Publishing })
            {
                var stoppedBundle = Bridge.Run(bundle, (stage, done, total) => stage == stop ? 1 : 0);
                Check(stoppedBundle.Code == 2 && !File.Exists(bundled), $"cancel Bundle at {stop}");
            }
            await window.Run();
            Check(window.Report.Text.Contains("Verified 2 discs"), window.Report.Text);
            Check(window.Report.Text.Contains("Reused 1 block,"), window.Report.Text);
            byte[] savedSet = File.ReadAllBytes(bundled);
            await window.Run();
            Check(window.Report.Text.Contains("already exists") && savedSet.SequenceEqual(File.ReadAllBytes(bundled)),
                "bundle preserves existing output");
            var order = Run(new Request { action = "verify", input = bundled, dat = dat });
            Check(order.discs[0].release == "Disc 2" && order.discs[1].release == "Disc 1", "ordered bundle");
            window.Navigation.SelectedItem = items["verify"];
            window.Source.Text = bundled;
            window.SkipDatCheck.IsChecked = false;
            window.Dat.Text = dat;
            window.DiscNumber.Text = "1";
            await window.Run();
            Check(window.Report.Text.StartsWith("Disc 1") && window.Report.Text.Contains("entry for Disc 2."),
                "verify selected disc in set order");
            window.DiscNumber.Text = "3";
            await window.Run();
            Check(window.Report.Text.Contains("Invalid disc number 3"), "out of range");
            window.DiscNumber.Text = "0";
            await window.Run();
            Check(window.Report.Text.Contains("starting at 1"), "one-based disc input");
            window.Navigation.SelectedItem = items["extract"];
            Check(window.DiscNumber.Text == "2", "preserve extraction selection");
            window.Source.Text = archive;
            Check(window.DiscNumber.Visibility == Visibility.Collapsed && window.DiscNumber.Text == "", "clear disc on input change");
            window.Navigation.SelectedItem = items["archive"];
            Check(window.AddSources.Flyout is MenuFlyout addMenu &&
                addMenu.Placement == Microsoft.UI.Xaml.Controls.Primitives.FlyoutPlacementMode.BottomEdgeAlignedLeft &&
                addMenu.Items.OfType<MenuFlyoutItem>().Select(item => item.Text).SequenceEqual(new[] { "Files…", "Folders…" }),
                "Add menu offers files and folders");
            var filters = window.CreateDiscPicker().FileTypeFilter;
            Check(filters.SequenceEqual(new[] { ".cdla", ".cue", ".bin" }), "Bundle picker file types");
            window.RemoveDisc(null, null);
            window.RemoveDisc(null, null);
            Check(window.KeepInputOrder.IsChecked == false, "new list defaults to automatic order");
            window.AddDiscs(new[] { second, archive });
            window.Output.Text = Path.Combine(root, "automatic.cdlas");
            await window.Run();
            Check(window.Report.Text.Contains("verified Redump DAT entries") &&
                window.DiscList.Items[0].ToString().Contains("one.cdla"), "automatic order from verified releases");
            var automatic = Run(new Request { action = "verify", input = window.Output.Text, dat = dat });
            Check(automatic.discs[0].release == "Disc 1" && automatic.discs[1].release == "Disc 2", "DAT disc order");
            window.RemoveDisc(null, null);
            window.RemoveDisc(null, null);
            string noTrack = Directory.CreateDirectory(Path.Combine(root, "no-track")).FullName;
            File.WriteAllText(Path.Combine(noTrack, "disc.sbi"), "sidecar");
            string noTrackOutput = Path.Combine(root, "no-track.cdla");
            var missingTrack = Run(new Request { action = "archive", input = noTrack, output = noTrackOutput, dat = dat }, false);
            Check(missingTrack.message.Contains("requires at least one BIN track") && !File.Exists(noTrackOutput),
                "archive requires a BIN track");
            string firstFolder = Path.Combine(setFolder, "disc-01");
            string secondFolder = Path.Combine(setFolder, "disc-02");
            window.AddDiscs(new[] { secondFolder });
            window.AddDiscFiles(new[] { Path.Combine(firstFolder, "disc.cue"), Path.Combine(firstFolder, "disc.bin") });
            Check(window.DiscList.Items.Count == 2 && window.DiscList.Items[0].ToString().Contains("disc-01")
                && window.DiscList.SelectedIndex == 0, "preview sorts folders and keeps CUE and BIN together");
            Check(window.OrderNote.Text == "Preview sorted by disc number. Verified Redump DAT entries take priority.",
                "numbered disc preview");
            window.AddDiscs(new[] { firstFolder });
            Check(window.DiscList.Items[0].ToString().Contains("disc-02") && window.OrderWarning.Visibility == Visibility.Visible &&
                window.OrderNote.Inlines[0].FontWeight.Weight == Microsoft.UI.Text.FontWeights.Bold.Weight &&
                window.OrderNote.Text == "Duplicate disc numbers. Preview uses input order. Verified Redump DAT entries take priority.",
                "ambiguous preview explains why it keeps input order");
            window.RemoveDisc(null, null);
            Check(window.OrderWarning.Visibility == Visibility.Collapsed &&
                window.DiscList.Items[0].ToString().Contains("disc-01") && window.OrderNote.Text.StartsWith("Preview sorted") &&
                window.OrderNote.Inlines[0].FontWeight.Weight != Microsoft.UI.Text.FontWeights.Bold.Weight,
                "resume sorting and clear warning emphasis after removing duplicate");
            window.DiscList.SelectedIndex = 1;
            window.Output.Text = Path.Combine(root, "from-folders.cdlas");
            window.Dat.Text = dat;
            await window.Run();
            Check(window.Report.Text.Contains("Verified 2 discs"), window.Report.Text);
            var folderSet = Run(new Request { action = "verify", input = window.Output.Text, dat = dat });
            Check(folderSet.discs[0].release == "Disc 1" && folderSet.discs[1].release == "Disc 2", "bundle folders");
            window.RemoveDisc(null, null);
            window.AddDiscFiles(new[] { second });
            window.Output.Text = Path.Combine(root, "mixed.cdlas");
            await window.Run();
            Check(window.Report.Text.Contains("Verified 2 discs"), "mix folder and CDLA");
            window.Navigation.SelectedItem = items["extract"];
            var conflict = Path.Combine(setFolder, "disc-02", "disc.sbi");
            File.WriteAllText(conflict, "keep");
            var declineSet = Bridge.Run(extractSet, delegate { return 0; }, _ => false);
            Check(declineSet.Code == 2 && File.ReadAllText(conflict) == "keep", "decline set replacement");

            string folder = Path.Combine(root, "original");
            var extract = new Request { action = "extract", input = archive, output = folder, dat = dat };
            var steps = new System.Collections.Generic.List<(Bridge.Stage stage, ulong done, ulong total)>();
            foreach (var stop in new[] { Bridge.Stage.Decoding, Bridge.Stage.Hashing,
                Bridge.Stage.CheckingFiles, Bridge.Stage.Publishing })
            {
                var stopped = Bridge.Run(extract, (stage, done, total) => stage == stop ? 1 : 0);
                Check(stopped.Code == 2 && !Directory.Exists(folder), $"cancel extraction at {stop}");
            }
            Result restored = Bridge.Run(extract, (stage, done, total) => {
                steps.Add((stage, done, total));
                return 0;
            });
            Check(restored.Code == 0 && steps.Count == 5 && steps[0] == (Bridge.Stage.Decoding, 0UL, 21348UL)
                && steps[1] == (Bridge.Stage.Hashing, 7116UL, 21348UL)
                && steps[2] == (Bridge.Stage.CheckingFiles, 14232UL, 21348UL)
                && steps[3] == (Bridge.Stage.Publishing, 0UL, 0UL)
                && steps[4].done == steps[4].total, "extraction progress with DAT");
            window.Navigation.SelectedItem = items["extract"];
            window.Source.Text = archive;
            window.Output.Text = Path.Combine(root, "without-dat");
            Directory.CreateDirectory(window.Output.Text);
            Check((string)window.Output.Header == "Destination Folder", "destination folder label");
            window.SkipDatCheck.IsChecked = true;
            Task pending = window.Run();
            Check(window.Cancel.Visibility == Visibility.Visible && window.Cancel.IsEnabled, "Extract Cancel button");
            window.RequestCancellation();
            await pending;
            Check(window.Status.Title == "Cancelled" && !Directory.EnumerateFileSystemEntries(window.Output.Text).Any(),
                "cancel from the Extract screen");
            await window.Run();
            Check(window.Report.Text.Contains("All 3 restored files matched the original files’ SHA-256 checksums saved in the archive.")
                && window.Report.Text.Contains("Redump DAT check skipped."), "extraction without DAT");
            string existing = Path.Combine(folder, "disc.bin");
            string other = Path.Combine(folder, "keep.txt");
            File.WriteAllText(existing, "old");
            File.WriteAllText(other, "keep");
            var stoppedExisting = Bridge.Run(extract,
                (stage, done, total) => stage == Bridge.Stage.Publishing ? 1 : 0, _ => true);
            Check(stoppedExisting.Code == 2 && File.ReadAllText(existing) == "old"
                && File.ReadAllText(other) == "keep" && Directory.GetFileSystemEntries(folder).Length == 4,
                "cancel before replacement");
            var declined = Bridge.Run(extract, delegate { return 0; }, _ => false);
            Check(declined.Code == 2 && File.ReadAllText(existing) == "old", "decline replacement");
            var accepted = Bridge.Run(extract, delegate { return 0; }, names =>
                names.SequenceEqual(new[] { "disc.bin", "disc.cue", "disc.sbi" }));
            Check(accepted.Code == 0 && new FileInfo(existing).Length == 7056
                && File.ReadAllText(other) == "keep", "replace only conflicts");
            File.Delete(other);
            string analysis = Run(new Request { action = "analyze", input = folder }).analysis;
            var cancelledAnalysis = Bridge.Run(new Request { action = "analyze", input = folder },
                (stage, done, total) => stage == Bridge.Stage.Planning ? 1 : 0);
            Check(cancelledAnalysis.Code == 2 && cancelledAnalysis.message == "Analysis cancelled."
                && cancelledAnalysis.analysis == null, "Analyze cancellation without a partial report");
            window.Navigation.SelectedItem = items["analyze"];
            Check((string)window.Start.Content == "Analyze", "analysis action");
            Check(window.InputFileTypes.SequenceEqual(new[] { ".cue", ".bin" }), "Analyze picker file types");
            foreach (string file in new[] { "disc.cue", "disc.BIN" })
            {
                window.Source.Text = Path.Combine(folder, file);
                await CancelOperation(window, "Analyze");
                await window.Run();
                Check(window.Status.Title == "Analysis Complete" && analysis.Length > 0
                    && window.Report.Text == analysis, "Analyze whole disc from " + file);
            }
            window.Navigation.SelectedItem = items["verify"];
            Check(window.InputFileTypes.SequenceEqual(new[] { ".cdla", ".cdlas" }), "Verify picker file types");
            window.Navigation.SelectedItem = items["archive"];
            window.RemoveDisc(null, null);
            window.RemoveDisc(null, null);
            window.AddDiscs(new[] { folder });
            window.Output.Text = Path.Combine(root, "cancelled.cdla");
            window.Dat.Text = dat;
            pending = window.Run();
            Check(window.Cancel.Visibility == Visibility.Visible && window.Cancel.IsEnabled, "Archive Cancel button");
            window.RequestCancellation();
            await pending;
            Check(window.Status.Title == "Cancelled" && !File.Exists(window.Output.Text), "cancel from Archive");
            await window.Run();
            Check(File.Exists(window.Output.Text), "retry from Archive");

            foreach (string preset in new[] { "Fast", "Balanced", "Maximum" })
            {
                string copy = Path.Combine(root, preset + ".cdla");
                var create = new Request { action = "archive", input = folder, output = copy, dat = dat, preset = preset };
                var stages = new System.Collections.Generic.List<Bridge.Stage>();
                Result created = Bridge.Run(create, (stage, done, total) => {
                    if (stages.Count == 0 || stages[^1] != stage) stages.Add(stage);
                    return 0;
                });
                Check(created.Code == 0 && stages.SequenceEqual(Enum.GetValues<Bridge.Stage>().Take((int)Bridge.Stage.Publishing)),
                    "creation stages for " + preset);
                Check(created.Describe("archive").Contains("all 3 files before compression and after decompression."),
                    "source checksum explanation");
                Check(!created.Describe("archive").Contains(".cdlap"), "no replacement notice for new files");
                Check(Run(create, false).message == $"Output already exists at {copy}. Choose a different name.",
                    "existing archive path should display exactly as entered");
                create.overwrite = true;
                byte[] previous = File.ReadAllBytes(copy);
                Result stoppedArchive = Bridge.Run(create, (stage, done, total) => stage == Bridge.Stage.Publishing ? 1 : 0);
                Check(stoppedArchive.Code == 2 && previous.SequenceEqual(File.ReadAllBytes(copy)),
                    "cancel before replacing " + preset);
                Check(Run(create).Describe("archive").Contains("with Protect"), "replacement reminder");
                extract.input = copy;
                extract.output = Path.Combine(root, preset);
                Run(extract);
                Check(Directory.GetFiles(extract.output).Length == 3, "file count");
                foreach (string file in Directory.GetFiles(folder))
                    Check(File.ReadAllBytes(file).SequenceEqual(File.ReadAllBytes(
                        Path.Combine(extract.output, Path.GetFileName(file)))), "restored " + file);
            }

            foreach (bool useDouble in new[] { false, true })
            {
                string source = useDouble ? set : archive;
                string protectionFile = Path.Combine(root, Path.ChangeExtension(Path.GetFileName(source), ".cdlap"));
                window.Navigation.SelectedItem = items["protection"];
                var tabs = window.ProtectionTabs;
                if (useDouble) tabs.SelectedItem = tabs.Items[0];
                Check((string)window.Start.Content == "Protect" && window.SkipDatCheck.IsChecked == false, "Protect tab");
                window.Source.Text = source;
                window.Output.Text = "";
                var save = window.CreateArchivePicker();
                Check(save.DefaultFileExtension == ".cdlap" && save.SuggestedFileName == Path.GetFileNameWithoutExtension(source)
                    && window.SkipDatCheck.Visibility == Visibility.Collapsed
                    && (string)window.ProtectionLevel.SelectedItem == "Single parity", "Protect defaults");
                window.Output.Text = protectionFile;
                window.Dat.Text = "";
                await window.Run();
                Check(window.Report.Text.Contains("Choose a local Redump DAT") && !File.Exists(protectionFile), "Protect requires DAT");
                window.Dat.Text = dat;
                window.ProtectionLevel.SelectedIndex = useDouble ? 1 : 0;
                window.Navigation.SelectedItem = items["verify"];
                window.Navigation.SelectedItem = items["protection"];
                Check((string)window.ProtectionLevel.SelectedItem == (useDouble ? "Double parity" : "Single parity"),
                    "saved protection level");
                await CancelOperation(window, "Protect");
                Check(!File.Exists(protectionFile), "cancelled protection");
                await window.Run();
                Check(window.Report.Text == (useDouble
                    ? "Verified archive and created a protection file with double parity."
                    : "Verified archive and created a protection file with single parity."), window.Report.Text);
                var bytes = File.ReadAllBytes(protectionFile);
                await window.Run();
                Check(window.Report.Text.Contains("already exists") && bytes.SequenceEqual(File.ReadAllBytes(protectionFile)), "protect existing output");
                tabs.SelectedItem = tabs.Items[1];
                Check((string)window.Start.Content == "Check Protection" && window.Source.Text == source
                    && window.Dat.Text == dat && window.ProtectionFile.Text != protectionFile
                    && window.ParityOptions.Visibility == Visibility.Collapsed
                    && window.SkipDatCheck.Visibility == Visibility.Visible, "Check Protection tab");
                window.Source.Text = "another.cdla";
                window.Dat.Text = "another.dat";
                window.ProtectionFile.Text = "existing.cdlap";
                window.SkipDatCheck.IsChecked = true;
                tabs.SelectedItem = tabs.Items[0];
                Check(window.Source.Text == "another.cdla" && window.Dat.Text == "another.dat"
                    && window.Output.Text == protectionFile && window.SkipDatCheck.IsChecked == false
                    && window.ProtectionLevel.SelectedIndex == (useDouble ? 1 : 0), "shared inputs and Protect options");
                window.Source.Text = source;
                window.Dat.Text = dat;
                tabs.SelectedItem = tabs.Items[1];
                Check(window.ProtectionFile.Text == "existing.cdlap" && window.SkipDatCheck.IsChecked == true, "saved check options");
                window.ProtectionFile.Text = protectionFile;
                window.SkipDatCheck.IsChecked = false;
                await CancelOperation(window, "Check Protection");
                Check(bytes.SequenceEqual(File.ReadAllBytes(protectionFile)), "cancelled check preserves protection");
                await window.Run();
                Check(window.Report.Text.Contains("protection file matches"), window.Report.Text);
                window.SkipDatCheck.IsChecked = true;
                await window.Run();
                Check(window.Report.Text.Contains("DAT check skipped"), window.Report.Text);
                if (useDouble)
                {
                    string damagedSet = Path.Combine(root, "damaged.cdlas");
                    byte[] setBytes = File.ReadAllBytes(set);
                    setBytes[10] ^= 1;
                    File.WriteAllBytes(damagedSet, setBytes);
                    window.Navigation.SelectedItem = items["recover"];
                    window.Source.Text = damagedSet;
                    window.Output.Text = Path.Combine(root, "recovered.cdlas");
                    window.Dat.Text = dat;
                    window.ProtectionFile.Text = protectionFile;
                    window.SkipDatCheck.IsChecked = false;
                    Check(window.CreateArchivePicker().DefaultFileExtension == ".cdlas", "recover set picker");
                    await CancelOperation(window, "Recover set");
                    Check(!File.Exists(window.Output.Text), "cancel set recovery");
                    await window.Run();
                    Check(File.ReadAllBytes(window.Output.Text).SequenceEqual(File.ReadAllBytes(set))
                        && File.ReadAllBytes(damagedSet).SequenceEqual(setBytes), "recover exact set");
                    window.Navigation.SelectedItem = items["protection"];
                    Check((string)window.Start.Content == "Check Protection", "remember last protection tab");
                }
                bytes[^1] ^= 1;
                File.WriteAllBytes(protectionFile, bytes);
                await window.Run();
                Check(window.Report.Text.Contains("differs") && bytes.SequenceEqual(File.ReadAllBytes(protectionFile)), "bad parity");
            }

            byte[] original = File.ReadAllBytes(archive);
            byte[] damaged = (byte[])original.Clone();
            damaged[10] ^= 1;
            File.WriteAllBytes(archive, damaged);
            Run(verify, false);
            string recovered = Path.Combine(root, "recovered.cdla");
            var repair = new Request { action = "recover", input = archive, output = recovered,
                protection_file = WriteFixture(root, "single.cdlap"), dat = dat };
            window.Navigation.SelectedItem = items["recover"];
            window.Source.Text = archive;
            window.ProtectionFile.Text = repair.protection_file;
            window.Output.Text = recovered;
            window.SkipDatCheck.IsChecked = false;
            window.Dat.Text = dat;
            await CancelOperation(window, "Recover");
            foreach (var stop in new[] { Bridge.Stage.CheckingProtection, Bridge.Stage.Rebuilding,
                Bridge.Stage.VerifyingArchive, Bridge.Stage.Publishing })
            {
                Result stoppedRepair = Bridge.Run(repair, (stage, done, total) => stage == stop ? 1 : 0);
                Check(stoppedRepair.Code == 2 && !File.Exists(recovered), $"cancel recovery at {stop}");
            }
            await window.Run();
            Check(window.Status.Title == "Archive Recovered and Verified", window.Report.Text);
            Check(File.ReadAllBytes(recovered).SequenceEqual(original), "recovered bytes");
            Check(File.ReadAllBytes(archive).SequenceEqual(damaged), "input preserved");
            await ValidateFields(window, Path.Combine(root, "validation"));
            await ValidateConfirmations(window, Path.Combine(root, "confirmations"));
            window.Navigation.SelectedItem = items["batch"];
            await ValidateBatch(window, Path.Combine(root, "batch"), dat);
            Console.WriteLine("Desktop smoke tests passed");
            return 0;
        }
        catch (Exception error)
        {
            Console.Error.WriteLine(error);
            return 1;
        }
        finally { Directory.Delete(root, true); }
    }
}
