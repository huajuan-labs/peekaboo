// Local OCR sidecar for Peekaboo (Windows 10/11, Windows.Media.Ocr).
//
// This executable is an optional sidecar: it is never linked into peekaboo-core,
// peekaboo-gui or peekaboo-mcp, needs no model download and works fully offline
// using the OCR language packs already installed in Windows.
//
// Two invocation modes share the same recognition engine:
//   * `peekaboo-ocr <IMAGE>` — prints one JSON object (MCP `ocr` / `peekaboo ocr` protocol).
//   * `peekaboo-ocr` (no args) — reads one JSON object per line on stdin and writes
//     one JSON object per line on stdout (`peekaboo-packs` line-JSON protocol):
//       {"op":"ping"}                 -> {"ok":true,"schema_version":1}
//       {"op":"ocr","path":"..."}     -> {"schema_version":1,"text":...,"blocks":[...]}
//     Also accepts {"path":"..."} without "op". Errors are returned as
//     {"schema_version":1,"error":"..."} so the supervisor stays alive.
//
// Kept C# 5 compatible for the .NET Framework csc.exe bundled with Windows.

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using Windows.Foundation;
using Windows.Globalization;
using Windows.Graphics.Imaging;
using Windows.Media.Ocr;
using Windows.Storage;
using Windows.Storage.Streams;

internal static class PeekabooOcr
{
    private const int SchemaVersion = 1;

    private static int Main(string[] args)
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        if (args.Length == 1)
        {
            try
            {
                Console.WriteLine(Recognize(args[0]));
                return 0;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine("peekaboo-ocr: " + ex.Message);
                return 1;
            }
        }
        if (args.Length == 0)
        {
            return RunLineJson();
        }
        Console.Error.WriteLine("usage: peekaboo-ocr [IMAGE_PATH]");
        return 2;
    }

    private static int RunLineJson()
    {
        var serializer = new JavaScriptSerializer();
        string line;
        while ((line = Console.In.ReadLine()) != null)
        {
            line = line.Trim();
            if (line.Length == 0)
            {
                continue;
            }
            string reply;
            try
            {
                object parsed = serializer.DeserializeObject(line);
                var request = parsed as Dictionary<string, object>;
                if (request == null)
                {
                    throw new Exception("request must be a JSON object");
                }
                object opValue;
                string op = request.TryGetValue("op", out opValue) && opValue != null
                    ? Convert.ToString(opValue, CultureInfo.InvariantCulture)
                    : "ocr";
                if (op == "ping")
                {
                    reply = "{\"ok\":true,\"schema_version\":1}";
                }
                else if (op == "ocr" || op == "recognize")
                {
                    object pathValue;
                    if (!request.TryGetValue("path", out pathValue) || pathValue == null)
                    {
                        throw new Exception("missing image path");
                    }
                    reply = Recognize(Convert.ToString(pathValue, CultureInfo.InvariantCulture));
                }
                else
                {
                    throw new Exception("unsupported op '" + op + "'");
                }
            }
            catch (Exception ex)
            {
                reply = ErrorReply(ex.Message);
            }
            Console.Out.WriteLine(reply);
            Console.Out.Flush();
        }
        return 0;
    }

    private static string ErrorReply(string message)
    {
        return "{\"error\":" + JsonString(message) + ",\"schema_version\":1}";
    }

    private static string Recognize(string path)
    {
        return RecognizeAsync(path).GetAwaiter().GetResult();
    }

    private static async Task<string> RecognizeAsync(string path)
    {
        if (string.IsNullOrWhiteSpace(path))
        {
            throw new Exception("missing image path");
        }
        string full = Path.GetFullPath(path);
        if (!File.Exists(full))
        {
            throw new Exception("cannot read image '" + path + "'");
        }

        StorageFile file = await StorageFile.GetFileFromPathAsync(full).AsTask();
        IRandomAccessStream stream = await file.OpenAsync(FileAccessMode.Read).AsTask();
        BitmapDecoder decoder = await BitmapDecoder.CreateAsync(stream).AsTask();
        SoftwareBitmap bitmap = await decoder.GetSoftwareBitmapAsync(
            BitmapPixelFormat.Bgra8, BitmapAlphaMode.Premultiplied).AsTask();
        try
        {
            OcrEngine engine = CreateEngine();
            OcrResult result = await engine.RecognizeAsync(bitmap).AsTask();
            return EncodeResult(result, engine.RecognizerLanguage.LanguageTag);
        }
        finally
        {
            if (bitmap != null)
            {
                bitmap.Dispose();
            }
        }
    }

    private static OcrEngine CreateEngine()
    {
        string raw = Environment.GetEnvironmentVariable("PEEKABOO_OCR_LANGUAGES");
        if (!string.IsNullOrWhiteSpace(raw))
        {
            string[] requested = raw.Split(new char[] { ',' }, StringSplitOptions.RemoveEmptyEntries);
            var unavailable = new List<string>();
            foreach (string entry in requested)
            {
                string tag = entry.Trim();
                if (tag.Length == 0)
                {
                    continue;
                }
                OcrEngine engine = OcrEngine.TryCreateFromLanguage(new Language(tag));
                if (engine != null)
                {
                    return engine;
                }
                unavailable.Add(tag);
            }
            throw new Exception("Windows.Media.Ocr has no installed language pack for: " +
                string.Join(", ", unavailable.ToArray()));
        }

        OcrEngine fromProfile = OcrEngine.TryCreateFromUserProfileLanguages();
        if (fromProfile != null)
        {
            return fromProfile;
        }
        OcrEngine fallback = OcrEngine.TryCreateFromLanguage(new Language("en-US"));
        if (fallback != null)
        {
            return fallback;
        }
        throw new Exception("Windows.Media.Ocr is unavailable: install an OCR language pack in Windows Settings");
    }

    private static string EncodeResult(OcrResult result, string languageTag)
    {
        var blocks = new List<string>();
        var lines = new List<string>();
        foreach (OcrLine line in result.Lines)
        {
            int left = int.MaxValue;
            int top = int.MaxValue;
            int right = int.MinValue;
            int bottom = int.MinValue;
            foreach (OcrWord word in line.Words)
            {
                Rect rect = word.BoundingRect;
                left = Math.Min(left, (int)Math.Round(rect.X));
                top = Math.Min(top, (int)Math.Round(rect.Y));
                right = Math.Max(right, (int)Math.Round(rect.X + rect.Width));
                bottom = Math.Max(bottom, (int)Math.Round(rect.Y + rect.Height));
            }
            if (left == int.MaxValue)
            {
                continue;
            }
            // Windows.Media.Ocr does not expose a per-line confidence value.
            string block = string.Format(CultureInfo.InvariantCulture,
                "{{\"bbox\":[{0},{1},{2},{3}],\"confidence\":1.0,\"text\":{4}}}",
                left, top, right - left, bottom - top, JsonString(line.Text));
            blocks.Add(block);
            lines.Add(line.Text);
        }
        return string.Format(CultureInfo.InvariantCulture,
            "{{\"blocks\":[{0}],\"languages\":[{1}],\"schema_version\":{2},\"text\":{3}}}",
            string.Join(",", blocks.ToArray()), JsonString(languageTag), SchemaVersion,
            JsonString(string.Join("\n", lines.ToArray())));
    }

    private static string JsonString(string value)
    {
        if (value == null)
        {
            return "null";
        }
        var sb = new StringBuilder(value.Length + 2);
        sb.Append('"');
        foreach (char c in value)
        {
            switch (c)
            {
                case '\\': sb.Append("\\\\"); break;
                case '"': sb.Append("\\\""); break;
                case '\n': sb.Append("\\n"); break;
                case '\r': sb.Append("\\r"); break;
                case '\t': sb.Append("\\t"); break;
                default:
                    if (c < 0x20)
                    {
                        sb.Append("\\u").Append(((int)c).ToString("x4", CultureInfo.InvariantCulture));
                    }
                    else
                    {
                        sb.Append(c);
                    }
                    break;
            }
        }
        sb.Append('"');
        return sb.ToString();
    }
}
