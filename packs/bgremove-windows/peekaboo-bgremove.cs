// Local on-demand background removal sidecar for Windows (M4-07).
//
// Speaks the same one-line-JSON request and progress/result contract as
// packs/bgremove/peekaboo-bgremove.swift (M4-03). Uses only the OS-provided
// .NET Framework GDI+ (System.Drawing) implementation: border-connected colour
// segmentation with a 2 px feather, composited onto transparent / white / black.
// No cloud calls, no model weights, no telemetry, no third-party DLL.
//
// Limitation (documented in docs/BG-REMOVE.md): this OS-only sidecar removes
// uniform or studio-like backgrounds, not arbitrary people or objects. For
// general matting, supply a local backend via PEEKABOO_BGREMOVE_BIN.
//
// Kept C# 5 compatible for the .NET Framework 4.x csc.exe bundled with Windows.

using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Web.Script.Serialization;

internal static class PeekabooBgRemove
{
    private const int SchemaVersion = 1;
    private const int MaxPixels = 200000000;
    private const long MaxOutputBytes = 128L * 1024 * 1024;
    private const int DefaultTolerance = 32;
    private const int Softness = 24;

    private static readonly JavaScriptSerializer Serializer = new JavaScriptSerializer();

    private static int Main(string[] args)
    {
        Console.InputEncoding = Encoding.UTF8;
        Console.OutputEncoding = new UTF8Encoding(false);
        if (args.Length != 0)
        {
            Console.Error.WriteLine("usage: peekaboo-bgremove (reads one line-JSON request on stdin)");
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
            if (AsText(request, "op") != "remove_bg")
            {
                throw new Exception("unsupported op");
            }
            string background = AsText(request, "background");
            if (background != "transparent" && background != "white" && background != "black")
            {
                throw new Exception("background must be transparent, white or black");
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
            int tolerance = AsInt(request, "tolerance", DefaultTolerance);
            if (tolerance < 8 || tolerance > 128)
            {
                throw new Exception("tolerance must be 8..=128");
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
                if ((long)width * height > MaxPixels)
                {
                    throw new Exception("source image exceeds the 200 MP ceiling");
                }

                Emit(35, "segment");
                BitmapData srcData = input.LockBits(new Rectangle(0, 0, width, height),
                    ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
                byte[] pixels;
                int stride;
                try
                {
                    stride = srcData.Stride;
                    pixels = new byte[stride * height];
                    Marshal.Copy(srcData.Scan0, pixels, 0, pixels.Length);
                }
                finally
                {
                    input.UnlockBits(srcData);
                }

                byte[] backgroundColour = SampleBackground(pixels, stride, width, height);
                bool[] isBackground = FloodBackground(pixels, stride, width, height,
                    backgroundColour, tolerance);

                Emit(70, "composite");
                byte[] outPixels = Composite(pixels, stride, width, height, isBackground,
                    backgroundColour, tolerance, background);
                using (var output = new Bitmap(width, height, PixelFormat.Format32bppArgb))
                {
                    BitmapData dstData = output.LockBits(new Rectangle(0, 0, width, height),
                        ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
                    try
                    {
                        Marshal.Copy(outPixels, 0, dstData.Scan0, outPixels.Length);
                    }
                    finally
                    {
                        output.UnlockBits(dstData);
                    }
                    Emit(95, "verify");
                    output.Save(outputPath, ImageFormat.Png);
                }
            }

            long outputBytes = new FileInfo(outputPath).Length;
            if (outputBytes > MaxOutputBytes)
            {
                throw new Exception("output PNG exceeds the 128 MiB ceiling");
            }
            EmitResult(outputPath, ElapsedMs(started), inputBytes, outputBytes);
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
            g.DrawImage(source, 0, 0, source.Width, source.Height);
        }
        return copy;
    }

    /// Estimates the backdrop colour from the four 8x8 corner patches.
    private static byte[] SampleBackground(byte[] pixels, int stride, int width, int height)
    {
        long r = 0, g = 0, b = 0, count = 0;
        int patch = Math.Min(8, Math.Min(width, height));
        for (int py = 0; py < 2; py++)
        {
            int y0 = py == 0 ? 0 : height - patch;
            for (int px = 0; px < 2; px++)
            {
                int x0 = px == 0 ? 0 : width - patch;
                for (int y = y0; y < y0 + patch; y++)
                {
                    int row = y * stride;
                    for (int x = x0; x < x0 + patch; x++)
                    {
                        int i = row + x * 4;
                        b += pixels[i];
                        g += pixels[i + 1];
                        r += pixels[i + 2];
                        count++;
                    }
                }
            }
        }
        return new byte[]
        {
            (byte)(b / count),
            (byte)(g / count),
            (byte)(r / count),
        };
    }

    private static int Distance(byte[] pixels, int index, byte[] background)
    {
        int db = Math.Abs(pixels[index] - background[0]);
        int dg = Math.Abs(pixels[index + 1] - background[1]);
        int dr = Math.Abs(pixels[index + 2] - background[2]);
        return Math.Max(db, Math.Max(dg, dr));
    }

    /// 4-connected flood-fill seeded from every border pixel within `tolerance`.
    private static bool[] FloodBackground(byte[] pixels, int stride, int width, int height,
        byte[] background, int tolerance)
    {
        bool[] visited = new bool[width * height];
        var queue = new Queue<int>();
        for (int x = 0; x < width; x++)
        {
            Seed(pixels, stride, x, 0, width, height, background, tolerance, visited, queue);
            Seed(pixels, stride, x, height - 1, width, height, background, tolerance, visited, queue);
        }
        for (int y = 0; y < height; y++)
        {
            Seed(pixels, stride, 0, y, width, height, background, tolerance, visited, queue);
            Seed(pixels, stride, width - 1, y, width, height, background, tolerance, visited, queue);
        }
        int[] dx = new int[] { 1, -1, 0, 0 };
        int[] dy = new int[] { 0, 0, 1, -1 };
        while (queue.Count > 0)
        {
            int pos = queue.Dequeue();
            int x = pos % width;
            int y = pos / width;
            for (int n = 0; n < 4; n++)
            {
                int nx = x + dx[n];
                int ny = y + dy[n];
                if (nx < 0 || nx >= width || ny < 0 || ny >= height) { continue; }
                int npos = ny * width + nx;
                if (visited[npos]) { continue; }
                int index = ny * stride + nx * 4;
                if (Distance(pixels, index, background) <= tolerance)
                {
                    visited[npos] = true;
                    queue.Enqueue(npos);
                }
            }
        }
        return visited;
    }

    private static void Seed(byte[] pixels, int stride, int x, int y, int width, int height,
        byte[] background, int tolerance, bool[] visited, Queue<int> queue)
    {
        int pos = y * width + x;
        if (visited[pos]) { return; }
        int index = y * stride + x * 4;
        if (Distance(pixels, index, background) <= tolerance)
        {
            visited[pos] = true;
            queue.Enqueue(pos);
        }
    }

    /// Builds a straight-alpha RGBA bitmap with a 2 px feather along the cutout edge.
    private static byte[] Composite(byte[] pixels, int stride, int width, int height,
        bool[] isBackground, byte[] background, int tolerance, string mode)
    {
        byte[] output = new byte[pixels.Length];
        int fill = mode == "white" ? 255 : 0;
        for (int y = 0; y < height; y++)
        {
            int row = y * stride;
            for (int x = 0; x < width; x++)
            {
                int pos = y * width + x;
                int i = row + x * 4;
                int keepAlpha;
                if (isBackground[pos])
                {
                    keepAlpha = 0;
                }
                else
                {
                    int dist = Distance(pixels, i, background);
                    if (dist < tolerance + Softness && NearBackground(isBackground, width, height, x, y, 2))
                    {
                        keepAlpha = (dist - tolerance) * 255 / Softness;
                    }
                    else
                    {
                        keepAlpha = 255;
                    }
                }
                if (keepAlpha < 0) { keepAlpha = 0; }
                if (keepAlpha > 255) { keepAlpha = 255; }
                int srcAlpha = pixels[i + 3];
                if (mode == "transparent")
                {
                    output[i] = pixels[i];
                    output[i + 1] = pixels[i + 1];
                    output[i + 2] = pixels[i + 2];
                    output[i + 3] = (byte)(srcAlpha * keepAlpha / 255);
                }
                else
                {
                    int inverse = 255 - keepAlpha;
                    output[i] = (byte)((pixels[i] * keepAlpha + fill * inverse) / 255);
                    output[i + 1] = (byte)((pixels[i + 1] * keepAlpha + fill * inverse) / 255);
                    output[i + 2] = (byte)((pixels[i + 2] * keepAlpha + fill * inverse) / 255);
                    output[i + 3] = 255;
                }
            }
        }
        return output;
    }

    private static bool NearBackground(bool[] isBackground, int width, int height, int x, int y, int radius)
    {
        for (int dy = -radius; dy <= radius; dy++)
        {
            int ny = y + dy;
            if (ny < 0 || ny >= height) { continue; }
            for (int dx = -radius; dx <= radius; dx++)
            {
                int nx = x + dx;
                if (nx < 0 || nx >= width) { continue; }
                if (isBackground[ny * width + nx]) { return true; }
            }
        }
        return false;
    }
}
