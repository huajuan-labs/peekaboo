// Local on-demand enhancement sidecar for Windows (M4-07).
//
// Speaks the same one-line-JSON request and progress/result contract as
// packs/upscale/peekaboo-upscale.swift (M4-02). Uses only the OS-provided
// .NET Framework GDI+ (System.Drawing) implementation: bicubic resampling
// for upscale, a 3x3 separable Gaussian for denoise, and an unsharp mask for
// deblur. No cloud calls, no model weights, no telemetry, no third-party DLL.
// The source image is opened read-only and a new PNG is written only after
// the enhancement succeeded; the viewer never links this process.
//
// Kept C# 5 compatible for the .NET Framework 4.x csc.exe bundled with Windows.

using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Web.Script.Serialization;

internal static class PeekabooUpscale
{
    private const int SchemaVersion = 1;
    private const int MaxPixels = 200000000;
    private const long MaxOutputBytes = 128L * 1024 * 1024;

    private static readonly JavaScriptSerializer Serializer = new JavaScriptSerializer();

    private static int Main(string[] args)
    {
        Console.InputEncoding = Encoding.UTF8;
        Console.OutputEncoding = new UTF8Encoding(false);
        if (args.Length != 0)
        {
            Console.Error.WriteLine("usage: peekaboo-upscale (reads one line-JSON request on stdin)");
            return 2;
        }
        string outputPath = null;
        bool outputExisted = false;
        try
        {
            string line = Console.In.ReadLine();
            if (string.IsNullOrWhiteSpace(line))
            {
                throw new Exception("empty request");
            }
            object parsed = Serializer.DeserializeObject(line);
            var request = parsed as Dictionary<string, object>;
            if (request == null)
            {
                throw new Exception("request must be a JSON object");
            }
            if (AsInt(request, "schema_version", -1) != SchemaVersion)
            {
                throw new Exception("unsupported schema_version");
            }
            if (AsText(request, "op") != "enhance")
            {
                throw new Exception("unsupported op");
            }
            string mode = AsText(request, "mode");
            if (mode != "denoise" && mode != "upscale" && mode != "deblur")
            {
                throw new Exception("mode must be denoise, upscale or deblur");
            }
            string sourcePath = AsText(request, "image");
            outputPath = AsText(request, "output");
            if (string.IsNullOrEmpty(sourcePath) || string.IsNullOrEmpty(outputPath))
            {
                throw new Exception("image and output must be strings");
            }
            sourcePath = Path.GetFullPath(sourcePath);
            outputPath = Path.GetFullPath(outputPath);
            outputExisted = File.Exists(outputPath);
            if (string.Equals(sourcePath, outputPath, StringComparison.OrdinalIgnoreCase))
            {
                throw new Exception("output must never be the source image");
            }
            if (!string.Equals(Path.GetExtension(outputPath), ".png", StringComparison.OrdinalIgnoreCase))
            {
                throw new Exception("output must be a .png file");
            }
            if (File.Exists(outputPath))
            {
                throw new Exception("output already exists; refusing to overwrite");
            }
            string parent = Path.GetDirectoryName(outputPath);
            if (string.IsNullOrEmpty(parent) || !Directory.Exists(parent))
            {
                throw new Exception("output directory does not exist");
            }
            int scale = AsInt(request, "scale", 1);
            if (mode == "upscale" && (scale < 1 || scale > 4))
            {
                throw new Exception("upscale factor must be 1..=4");
            }
            if (mode != "upscale")
            {
                scale = 1;
            }

            long inputBytes = new FileInfo(sourcePath).Length;
            DateTime started = DateTime.UtcNow;
            Emit(15, "load");

            using (Image source = Image.FromFile(sourcePath))
            using (Bitmap input = ToArgb(source))
            {
                int width = input.Width;
                int height = input.Height;
                if (width <= 0 || height <= 0)
                {
                    throw new Exception("source image has empty dimensions");
                }
                long pixels = (long)width * height * scale * scale;
                if (pixels > MaxPixels)
                {
                    throw new Exception(string.Format(
                        CultureInfo.InvariantCulture,
                        "enhanced raster would be {0} pixels, above the {1} pixel ceiling",
                        pixels, MaxPixels));
                }

                Emit(60, mode);
                Bitmap result;
                if (mode == "upscale" && scale > 1)
                {
                    result = Resample(input, width * scale, height * scale);
                }
                else
                {
                    result = Convolve(input, mode == "denoise" ? 1.0 : 0.6, mode == "deblur");
                }

                using (result)
                {
                    Emit(95, "verify");
                    result.Save(outputPath, ImageFormat.Png);
                    long outputBytes = new FileInfo(outputPath).Length;
                    if (outputBytes > MaxOutputBytes)
                    {
                        throw new Exception("output PNG exceeds the 128 MiB ceiling");
                    }
                    EmitResult(outputPath, ElapsedMs(started), inputBytes, outputBytes);
                }
            }
            return 0;
        }
        catch (Exception ex)
        {
            if (!string.IsNullOrEmpty(outputPath) && !outputExisted)
            {
                try { if (File.Exists(outputPath)) { File.Delete(outputPath); } } catch { }
            }
            EmitError(ex.Message);
            return 1;
        }
    }

    private static int AsInt(Dictionary<string, object> request, string key, int fallback)
    {
        object value;
        if (!request.TryGetValue(key, out value) || value == null)
        {
            return fallback;
        }
        if (value is int) { return (int)value; }
        if (value is long) { return (int)(long)value; }
        int parsed;
        if (int.TryParse(Convert.ToString(value, CultureInfo.InvariantCulture), NumberStyles.Integer,
            CultureInfo.InvariantCulture, out parsed))
        {
            return parsed;
        }
        return fallback;
    }

    private static string AsText(Dictionary<string, object> request, string key)
    {
        object value;
        return request.TryGetValue(key, out value) && value != null
            ? Convert.ToString(value, CultureInfo.InvariantCulture)
            : null;
    }

    private static int ElapsedMs(DateTime started)
    {
        return (int)Math.Round((DateTime.UtcNow - started).TotalMilliseconds);
    }

    private static void Emit(int progress, string stage)
    {
        var line = new Dictionary<string, object>();
        line["schema_version"] = SchemaVersion;
        line["event"] = "progress";
        line["progress"] = progress;
        line["stage"] = stage;
        Console.Out.WriteLine(Serializer.Serialize(line));
    }

    private static void EmitResult(string output, int wallMs, long inputBytes, long outputBytes)
    {
        var line = new Dictionary<string, object>();
        line["schema_version"] = SchemaVersion;
        line["event"] = "result";
        line["output"] = output;
        line["wall_ms"] = wallMs;
        line["gpu"] = false;
        line["input_bytes"] = inputBytes;
        line["output_bytes"] = outputBytes;
        Console.Out.WriteLine(Serializer.Serialize(line));
    }

    private static void EmitError(string message)
    {
        var line = new Dictionary<string, object>();
        line["schema_version"] = SchemaVersion;
        line["event"] = "error";
        line["error"] = message;
        Console.Out.WriteLine(Serializer.Serialize(line));
    }

    private static Bitmap ToArgb(Image source)
    {
        var copy = new Bitmap(source.Width, source.Height, PixelFormat.Format32bppArgb);
        using (Graphics g = Graphics.FromImage(copy))
        {
            g.CompositingMode = CompositingMode.SourceCopy;
            g.DrawImage(source, 0, 0, source.Width, source.Height);
        }
        return copy;
    }

    /// Bicubic resample with edge-clamped padding and SourceCopy compositing.
    /// GDI+ blending against a transparent destination or sampling beyond the
    /// source bounds bleeds transparency into the border pixels (alpha 138 on an
    /// opaque 16x12 fixture at 2x); replicating the edge strips keeps all bicubic
    /// taps inside the source image and preserves opaque alpha 255.
    private static Bitmap Resample(Bitmap source, int width, int height)
    {
        const int pad = 3;
        int sw = source.Width;
        int sh = source.Height;
        var padded = new Bitmap(sw + pad * 2, sh + pad * 2, PixelFormat.Format32bppArgb);
        using (Graphics pg = Graphics.FromImage(padded))
        {
            pg.CompositingMode = CompositingMode.SourceCopy;
            pg.InterpolationMode = InterpolationMode.NearestNeighbor;
            pg.PixelOffsetMode = PixelOffsetMode.Half;
            pg.DrawImage(source, pad, pad, sw, sh);
            pg.DrawImage(source, new Rectangle(0, pad, pad, sh),
                new Rectangle(0, 0, 1, sh), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(pad + sw, pad, pad, sh),
                new Rectangle(sw - 1, 0, 1, sh), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(pad, 0, sw, pad),
                new Rectangle(0, 0, sw, 1), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(pad, pad + sh, sw, pad),
                new Rectangle(0, sh - 1, sw, 1), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(0, 0, pad, pad),
                new Rectangle(0, 0, 1, 1), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(pad + sw, 0, pad, pad),
                new Rectangle(sw - 1, 0, 1, 1), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(0, pad + sh, pad, pad),
                new Rectangle(0, sh - 1, 1, 1), GraphicsUnit.Pixel);
            pg.DrawImage(source, new Rectangle(pad + sw, pad + sh, pad, pad),
                new Rectangle(sw - 1, sh - 1, 1, 1), GraphicsUnit.Pixel);
        }
        using (padded)
        {
            var scaled = new Bitmap(width, height, PixelFormat.Format32bppArgb);
            using (Graphics g = Graphics.FromImage(scaled))
            {
                g.CompositingMode = CompositingMode.SourceCopy;
                g.CompositingQuality = CompositingQuality.HighQuality;
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.SmoothingMode = SmoothingMode.HighQuality;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.DrawImage(padded, new Rectangle(0, 0, width, height),
                    pad, pad, sw, sh, GraphicsUnit.Pixel);
            }
            return scaled;
        }
    }

    /// Separable 3x3 Gaussian (denoise) or unsharp mask (deblur) on B/G/R,
    /// preserving alpha. Operates on a locked 32bpp ARGB bitmap so alpha is
    /// never premultiplied by GDI+ filtering.
    private static Bitmap Convolve(Bitmap source, double amount, bool unsharp)
    {
        int width = source.Width;
        int height = source.Height;
        var result = new Bitmap(width, height, PixelFormat.Format32bppArgb);
        BitmapData srcData = source.LockBits(new Rectangle(0, 0, width, height),
            ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        BitmapData dstData = result.LockBits(new Rectangle(0, 0, width, height),
            ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
        try
        {
            byte[] src = new byte[srcData.Stride * height];
            byte[] dst = new byte[dstData.Stride * height];
            Marshal.Copy(srcData.Scan0, src, 0, src.Length);
            int stride = srcData.Stride;
            for (int y = 0; y < height; y++)
            {
                int row = y * stride;
                for (int x = 0; x < width; x++)
                {
                    int i = row + x * 4;
                    dst[i + 3] = src[i + 3];
                    for (int c = 0; c < 3; c++)
                    {
                        double blur = BlurChannel(src, stride, width, height, x, y, c);
                        double value = unsharp
                            ? src[i + c] + amount * (src[i + c] - blur)
                            : blur;
                        dst[i + c] = (byte)Math.Max(0, Math.Min(255, (int)Math.Round(value)));
                    }
                }
            }
            Marshal.Copy(dst, 0, dstData.Scan0, dst.Length);
        }
        finally
        {
            source.UnlockBits(srcData);
            result.UnlockBits(dstData);
        }
        return result;
    }

    private static double BlurChannel(byte[] data, int stride, int width, int height, int x, int y, int channel)
    {
        double sum = 0;
        double weights = 0;
        for (int dy = -1; dy <= 1; dy++)
        {
            int ny = y + dy;
            if (ny < 0 || ny >= height) { continue; }
            int wy = dy == 0 ? 2 : 1;
            for (int dx = -1; dx <= 1; dx++)
            {
                int nx = x + dx;
                if (nx < 0 || nx >= width) { continue; }
                int wx = dx == 0 ? 2 : 1;
                int w = wx * wy;
                sum += data[ny * stride + nx * 4 + channel] * w;
                weights += w;
            }
        }
        return weights > 0 ? sum / weights : 0;
    }
}
