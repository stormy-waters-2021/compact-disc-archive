using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using CompactDiscArchive;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

internal static partial class Smoke
{
    static async Task ValidateFields(MainWindow window, string root)
    {
        Directory.CreateDirectory(root);
        string Local(string name) => Path.Combine(root, name);
        string archive = WriteFixture(root, "one.cdla");
        string set = WriteFixture(root, "pair.cdlas");
        string protectionFile = WriteFixture(root, "single.cdlap");
        string dat = WriteFixture(root, "discs.dat");
        File.Copy(archive, Local("second.cdla"));
        byte[] damagedParity = File.ReadAllBytes(protectionFile);
        damagedParity[^1] ^= 1;
        File.WriteAllBytes(Local("damaged.cdlap"), damagedParity);
        File.WriteAllText(Local("bad.dat"), "<invalid");
        File.WriteAllText(Local("bad.cdla"), "CDL?invalid archive");
        var originals = Directory.GetFiles(root).ToDictionary(path => path, File.ReadAllBytes);
        var items = window.Navigation.MenuItems.OfType<NavigationViewItem>().ToDictionary(item => (string)item.Tag);
        int failuresChecked = 0;

        async Task Reject(string expected)
        {
            await window.Run();
            string label = $"{window.Start.Content} expected '{expected}', got '{window.Report.Text}'";
            Check(window.Status.IsOpen && window.Status.Severity == InfoBarSeverity.Error
                && window.Status.Title == "Operation Failed" && window.Report.Text.Contains(expected), label);
            Check(window.Start.IsEnabled && window.Fields.IsEnabled && window.ProtectionTabs.IsEnabled
                && items.Values.All(item => item.IsEnabled) && window.Cancel.Visibility == Visibility.Collapsed,
                "Controls after " + label);
            // Check the whole directory so a stray staging file or extraction folder also fails the test.
            Check(Directory.GetFileSystemEntries(root).Length == originals.Count
                && originals.All(pair => File.Exists(pair.Key) && File.ReadAllBytes(pair.Key).SequenceEqual(pair.Value)),
                "Files changed after " + label);
            failuresChecked++;
        }

        async Task Invalid(TextBox field, string message, params string[] values)
        {
            string saved = field.Text;
            foreach (string value in values)
            {
                field.Text = value;
                await Reject(message);
            }
            field.Text = saved;
        }

        async Task DatErrors(string message)
        {
            await Invalid(window.Dat, message, "", "   ");
            await Invalid(window.Dat, "Read the extracted Redump XML DAT", Local("missing.dat"));
            await Invalid(window.Dat, "Invalid Redump XML DAT", Local("bad.dat"));
        }

        // Rust includes the Win32 code even when Windows localizes the accompanying message.
        const string notFound = "(os error 2)";
        window.Navigation.SelectedItem = items["archive"];
        while (window.DiscList.Items.Count > 0)
        {
            window.DiscList.SelectedIndex = 0;
            window.RemoveDisc(null, null);
        }
        window.Dat.Text = dat;
        window.Output.Text = Local("new.cdla");
        await Reject("Add at least one disc");
        try
        {
            window.AddDiscFiles(new[] { archive, dat });
            throw new Exception("Archive accepted a DAT as a disc");
        }
        catch (ArgumentException error)
        {
            Check(error.Message.Contains("Choose a .cdla, .cue or .bin") && window.DiscList.Items.Count == 0,
                "Invalid selection must not add a partial list");
        }
        window.AddDiscs(new[] { Local("missing-folder") });
        await Reject(notFound);
        window.RemoveDisc(null, null);
        window.AddDiscs(new[] { archive });
        await DatErrors("Choose a local Redump DAT file to create an archive.");
        await Invalid(window.Output, "Choose a destination.", "", "   ");
        await Invalid(window.Output, "Choose a New .cdla File", Local("new.zip"));
        await Invalid(window.Output, notFound, Local(@"missing\new.cdla"));
        await Invalid(window.Output, "different from the input archive", archive);
        window.AddDiscs(new[] { Local("second.cdla") });
        await DatErrors("Choose a local Redump DAT file to create a set.");
        await Invalid(window.Output, "Choose a new .cdlas file.", "", "   ");
        await Invalid(window.Output, "Choose a .cdlas output", Local("new.cdla"));
        await Invalid(window.Output, "Output already exists", set);
        await Invalid(window.Output, notFound, Local(@"missing\new.cdlas"));

        foreach (string operation in new[] { "verify", "extract", "protect", "check-protection", "recover" })
        {
            bool protection = operation is "protect" or "check-protection";
            window.Navigation.SelectedItem = items[protection ? "protection" : operation];
            if (protection)
                window.ProtectionTabs.SelectedItem = window.ProtectionTabs.Items[operation == "protect" ? 0 : 1];
            window.Source.Text = archive;
            window.Dat.Text = dat;
            window.SkipDatCheck.IsChecked = false;
            if (operation is "check-protection" or "recover") window.ProtectionFile.Text = protectionFile;
            string destination = operation switch {
                "extract" => "restored",
                "protect" => "new.cdlap",
                "recover" => "repaired.cdla",
                _ => null
            };
            if (destination != null) window.Output.Text = Local(destination);
            Check(window.InputFileTypes.SequenceEqual(new[] { ".cdla", ".cdlas" }), operation + " picker");
            await Invalid(window.Source, "Choose an Archive.", "", "   ");
            await Invalid(window.Source, notFound, Local("missing.cdla"));
            if (operation != "recover")
            {
                await Invalid(window.Source, "Unsupported archive signature", Local("bad.cdla"));
                await Invalid(window.Source, "CDLAP is a protection file", protectionFile);
            }
            await DatErrors(operation == "protect" ? "Choose a local Redump DAT file to create protection."
                : "Skip the Redump DAT Check");
            if (destination != null)
            {
                await Invalid(window.Output, "Choose a destination.", "", "   ");
                await Invalid(window.Output, notFound, Local(Path.Combine("missing", destination)));
            }
            if (operation is "verify" or "extract")
            {
                window.Source.Text = set;
                await Invalid(window.DiscNumber, "starting at 1", "0", "-1", "two", "1.5", "2147483648");
                await Invalid(window.DiscNumber, "Invalid disc number 3", "3");
                window.Source.Text = archive;
            }
            if (operation is "check-protection" or "recover")
            {
                await Invalid(window.ProtectionFile, "Choose a CDLAP file", "", "   ");
                await Invalid(window.ProtectionFile, notFound, Local("missing.cdlap"));
            }
            switch (operation)
            {
                case "extract":
                    await Invalid(window.Output, "Choose a destination folder", archive);
                    break;
                case "protect":
                    await Invalid(window.Output, "Choose a new .cdlap file.", Local("new.cdla"));
                    await Invalid(window.Output, "Output already exists", protectionFile);
                    break;
                case "check-protection":
                    await Invalid(window.ProtectionFile, "Invalid CDLAP header", archive);
                    await Invalid(window.Source, "differs from freshly generated parity", set);
                    break;
                case "recover":
                    await Invalid(window.Source, "Archive length mismatch", set);
                    await Invalid(window.ProtectionFile, "Recovery checksum mismatch", Local("damaged.cdlap"));
                    await Invalid(window.Output, "Output already exists", archive, protectionFile, set);
                    break;
            }
            if (operation != "protect")
            {
                // A stale DAT path must be ignored only when the user explicitly skips the check.
                window.Dat.Text = Local("missing.dat");
                window.SkipDatCheck.IsChecked = true;
                if (destination != null) window.Output.Text = Path.Combine(Path.GetDirectoryName(root), "skip-" + destination);
                await window.Run();
                Check(window.Status.Severity == InfoBarSeverity.Success && window.Report.Text.Contains(Result.DatSkipped),
                    operation + " skip DAT after validation errors: " + window.Report.Text);
                if (operation == "recover")
                    Check(File.ReadAllBytes(window.Output.Text).SequenceEqual(originals[archive]), "Recovered copy without DAT");
            }
        }

        window.Navigation.SelectedItem = items["analyze"];
        await Invalid(window.Source, "Choose an existing .cue or .bin file.", "", "   ", root, archive,
            dat, Local("missing.cue"), Local("missing.bin"));
        Console.WriteLine($"Checked {failuresChecked} rejected desktop submissions");
    }
}
