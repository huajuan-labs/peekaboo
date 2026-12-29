// Local Windows WIC platform decoder shim for Peekaboo's optional codec host route (M3-05).
// Speaks the same line-JSON protocol as packs/codec (ping / info / decode), using only
// Windows Imaging Component and installed OS/Store codecs. No network access, no
// telemetry, no LGPL code. Missing Store extensions are omitted from the ping probe
// so the viewer degrades cleanly to its unsupported_format error.
//
// Build locally with `powershell -File packs\platform-codec\build.ps1`.

using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Microsoft.Win32;

internal static class Program
{
    private const int DefaultMaxPixels = 50_000_000;
    private const int HardMaxPixels = 200_000_000;

    private static void Emit(object value)
    {
        var json = System.Web.Script.Serialization.JavaScriptSerializer
            .Serialize(value);
        Console.Out.WriteLine(json);
        Console.Out.Flush();
    }

    private static void Fail(string message)
    {
        Emit(new Dictionary<string, object>
        {
            ["schema_version"] = 1,
            ["error"] = message,
        });
        Environment.Exit(1);
    }

    // Runtime probe over the installed WIC decoders. HEIC/AVIF/JPEG XL/RAW on Windows
    // require optional Store extensions; a machine without them reports fewer decoders.
    private static List<string> ProbeDecoders()
    {
        var found = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        try
        {
            using (var root = Registry.LocalMachine.OpenSubKey(
                @"SOFTWARE\Microsoft\Windows\CurrentVersion\WICPipeline\Decoders"))
            {
                if (root != null)
                {
                    foreach (var name in root.GetSubKeyNames())
                    {
                        using (var child = root.OpenSubKey(name))
                        {
                            if (child == null) continue;
                            var friendly = child.GetValue("FriendlyName") as string ?? "";
                            var extensions = child.GetValue("Extensions") as string ?? "";
                            var text = (friendly + " " + extensions).ToLowerInvariant();
                            if (text.Contains("heic") || text.Contains("heif")) found.Add("HEIC");
                            if (text.Contains("avif")) found.Add("AVIF");
                            if (text.Contains("jpeg xl") || text.Contains("jxl")) found.Add("JPEG XL");
                            if (text.Contains("raw") || text.Contains("dng") || text.Contains("cr2") ||
                                text.Contains("nef") || text.Contains("arw")) found.Add("RAW");
                            if (text.Contains("webp")) found.Add("WebP");
                            if (text.Contains("tiff")) found.Add("TIFF");
                            if (text.Contains("gif")) found.Add("GIF");
                            if (text.Contains("bmp")) found.Add("BMP");
                            if (text.Contains("ico")) found.Add("ICO");
                        }
                    }
                }
            }
        }
        catch (Exception)
        {
            // Registry probe is best-effort; decode still fails cleanly when a codec is absent.
        }
        return found.OrderBy(x => x).ToList();
    }

    private static BitmapFrame LoadFrame(string path)
    {
        var decoder = BitmapDecoder.Create(
            new Uri(Path.GetFullPath(path)),
            BitmapCreateOptions.PreservePixelFormat,
            BitmapCacheOption.OnLoad);
        if (decoder.Frames.Count == 0) throw new InvalidOperationException("WIC decoder returned no frames");
        return decoder.Frames[0];
    }

    private static int Main()
    {
        var line = Console.In.ReadLine();
        if (string.IsNullOrWhiteSpace(line)) Fail("empty request");
        var serializer = new System.Web.Script.Serialization.JavaScriptSerializer();
        Dictionary<string, object> request;
        try
        {
            request = serializer.Deserialize<Dictionary<string, object>>(line);
        }
        catch (Exception e)
        {
            Fail("invalid request JSON: " + e.Message);
            return 1;
        }
        if (request == null) Fail("invalid request JSON");
        if (request.ContainsKey("schema_version") &&
            Convert.ToInt32(request["schema_version"]) != 1) Fail("unsupported schema_version");
        if (!request.TryGetValue("op", out var opObj) || !(opObj is string op)) Fail("missing op");

        switch (op)
        {
            case "ping":
                Emit(new Dictionary<string, object>
                {
                    ["schema_version"] = 1,
                    ["pong"] = true,
                    ["pack"] = "platform-codec",
                    ["version"] = "0.1.0",
                    ["platform"] = "windows-wic",
                    ["decoders"] = ProbeDecoders(),
                });
                return 0;
            case "info":
            {
                if (!request.TryGetValue("path", out var pathObj) || !(pathObj is string path))
                    Fail("missing path");
                try
                {
                    var frame = LoadFrame(path);
                    Emit(new Dictionary<string, object>
                    {
                        ["schema_version"] = 1,
                        ["op"] = "info",
                        ["width"] = frame.PixelWidth,
                        ["height"] = frame.PixelHeight,
                    });
                }
                catch (Exception e)
                {
                    Fail("WIC cannot read image header: " + e.Message);
                }
                return 0;
            }
            case "decode":
            {
                if (!request.TryGetValue("path", out var pathObj) || !(pathObj is string path) ||
                    !request.TryGetValue("out", out var outObj) || !(outObj is string output))
                    Fail("decode requires path and out");
                if (Path.GetFullPath(path).Equals(Path.GetFullPath(output), StringComparison.OrdinalIgnoreCase))
                    Fail("out must differ from path (the input is never overwritten)");
                if (File.Exists(output)) Fail("out already exists; refusing to overwrite");
                var maxPixels = request.TryGetValue("max_pixels", out var mp)
                    ? Convert.ToInt64(mp) : DefaultMaxPixels;
                if (maxPixels <= 0 || maxPixels > HardMaxPixels)
                    Fail("max_pixels must be 1...200000000");
                try
                {
                    var frame = LoadFrame(path);
                    var width = frame.PixelWidth;
                    var height = frame.PixelHeight;
                    if ((long)width * height > maxPixels)
                        Fail($"image is {width}x{height}, above max_pixels {maxPixels}");
                    var encoder = new PngBitmapEncoder();
                    encoder.Frames.Add(BitmapFrame.Create(frame));
                    using (var stream = File.Create(output))
                        encoder.Save(stream);
                    Emit(new Dictionary<string, object>
                    {
                        ["schema_version"] = 1,
                        ["op"] = "decode",
                        ["out"] = output,
                        ["width"] = width,
                        ["height"] = height,
                        ["png_bytes"] = new FileInfo(output).Length,
                    });
                }
                catch (Exception e)
                {
                    try { if (File.Exists(output)) File.Delete(output); } catch { }
                    Fail("WIC decode failed (required OS/Store codec may be missing): " + e.Message);
                }
                return 0;
            }
            default:
                Fail($"unknown op '{op}' (expected ping, info or decode)");
                return 1;
        }
    }
}
