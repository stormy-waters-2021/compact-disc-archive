using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

internal class Request
{
    public string action, input, output, dat, protection_file, preset;
    public string[] archives;
    public int? disc;
    public bool skip_dat_check, overwrite, double_parity, keep_input_order;
}

internal class Result
{
    internal const string DatSkipped = "Redump DAT check skipped.";
    internal const string RecreateRecovery = "recreate it for the new archive with Protect.";
    public int Code { get; set; }
    public string message { get; set; }
    public string analysis { get; set; }
    public Result[] discs { get; set; }
    public int? disc { get; set; }
    public int disc_count { get; set; }
    public int[] order { get; set; }
    public string order_note { get; set; }
    public string[] releases { get; set; }
    public ulong reused { get; set; }
    public string release { get; set; }
    public int? repaired { get; set; }
    public int? files { get; set; }
    public int? covered { get; set; }
    public string[] unlisted { get; set; }
    public bool skip_dat_check { get; set; }
    public bool double_parity { get; set; }
    public bool replaced { get; set; }

    public string Describe(string action)
    {
        if (Code != 0) return message;
        if (analysis != null) return analysis;
        if (discs != null)
        {
            var details = new StringBuilder();
            for (int i = 0; i < discs.Length; i++)
            {
                if (i > 0) details.AppendLine().AppendLine();
                details.AppendLine($"Disc {i + 1} of {discs.Length}").Append(discs[i].Describe(action));
            }
            return details.ToString();
        }
        if (action == "bundle")
        {
            string blocks = reused == 1 ? "1 block" : $"{reused} blocks";
            var summaryText = new StringBuilder($"Verified {disc_count} discs against the Redump DAT and original SHA-256 checksums. Reused {blocks}, including repeats within discs.");
            summaryText.AppendLine().Append(order_note);
            for (int i = 0; i < releases.Length; i++)
                summaryText.AppendLine().Append($"Disc {i + 1}  {releases[i]}");
            return summaryText.ToString();
        }
        if (action == "protect")
            return double_parity ? "Verified archive and created a protection file with double parity."
                                 : "Verified archive and created a protection file with single parity.";
        if (action == "check-protection")
            return "Archive verified and protection file matches." +
                (skip_dat_check ? $"\nStored SHA-256 hashes matched. {DatSkipped}" : "\nRedump DAT check passed.");
        if (repaired.HasValue)
            return "Verified the recovered copy. Repairs: " + repaired +
                (skip_dat_check ? $"\nStored SHA-256 hashes matched. {DatSkipped}" : "\nRedump DAT check passed.");
        string count = files == 1 ? "1 file" : $"{files} files";
        string checkedFiles = files == 1 ? "the file" : $"all {count}";
        string summary = action switch {
            "archive" => $"SHA-256 checksums matched for {checkedFiles} before compression and after decompression.",
            "extract" when files == 1 => "The restored file matched the original file’s SHA-256 checksum saved in the archive.",
            "extract" => $"All {files} restored files matched the original files’ SHA-256 checksums saved in the archive.",
            _ => $"{count} matched the SHA-256 hashes stored in the archive."
        };
        if (disc.HasValue) summary = $"Disc {disc}\n" + summary;
        if (skip_dat_check) return summary + "\n" + DatSkipped;
        if (replaced)
            summary = $"If you use a protection file (.cdlap), {RecreateRecovery}\n\n" + summary;
        summary += $"\n{covered} of {count} matched the Redump DAT entry for {release}.";
        if (unlisted.Length > 0) summary += "\nThe DAT did not list " + String.Join(", ", unlisted);
        return summary;
    }
}

internal static class Bridge
{
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    internal delegate int Progress(Stage stage, ulong done, ulong total);
    internal enum Stage : uint { CheckingSource = 1, Hashing, Planning, Compressing, Decoding, CheckingFiles, Publishing,
        VerifyingArchive, HashingArchive, ComputingParity, CheckingProtection, Rebuilding,
        SelectingDisc, CheckingHashes, CheckingDat, ComparingSource, CopyingBlocks, VerifyingSet, SelectingItem }
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate void Reply(IntPtr bytes, UIntPtr length);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate int Confirm(IntPtr bytes, UIntPtr length);

    [DllImport("cda_desktop.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int cda_run_v4(byte[] request, Progress progress, Confirm confirm, Reply reply);

    internal static Result Run(Request request, Progress progress, Func<string[], bool> confirm = null)
    {
        var json = new JsonSerializerOptions { IncludeFields = true };
        var input = Encoding.UTF8.GetBytes(JsonSerializer.Serialize(request, json) + "\0");
        byte[] response = null;
        int ConfirmFiles(IntPtr data, UIntPtr length)
        {
            try
            {
                var bytes = new byte[checked((int)length.ToUInt64())];
                Marshal.Copy(data, bytes, 0, bytes.Length);
                return confirm?.Invoke(JsonSerializer.Deserialize<string[]>(bytes)) == true ? 1 : 0;
            }
            catch (Exception) { return -1; } // Never unwind through native code.
        }
        int code = cda_run_v4(input, progress, ConfirmFiles, delegate(IntPtr data, UIntPtr length) {
            response = new byte[checked((int)length.ToUInt64())];
            Marshal.Copy(data, response, 0, response.Length);
        });
        var result = JsonSerializer.Deserialize<Result>(response);
        result.Code = code;
        return result;
    }
}
