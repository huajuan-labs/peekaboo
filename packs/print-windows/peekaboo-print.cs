// Local Windows print dialog sidecar (PRINT-02).
//
// Speaks one line-JSON request on stdin and one line-JSON event on stdout:
//   {"schema_version":1,"op":"print","image":"/abs/source.png",
//    "title":"source.png","width":1000,"height":800,"fit":true}
//   -> {"schema_version":1,"event":"printed","wall_ms":1234}
//   -> {"schema_version":1,"event":"cancelled"}
//   -> {"schema_version":1,"event":"error","error":"..."}
//
// Uses only the OS-provided .NET Framework System.Drawing.Printing.PrintDialog
// (paper size, orientation, copies, printer selection) and GDI+. No cloud calls,
// no model weights, no third-party runtime. The image is opened read-only and
// the source file is never modified.
//
// Kept C# 5 compatible for the .NET Framework 4.x csc.exe bundled with Windows.

using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Printing;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using System.Windows.Forms;

internal static class PeekabooPrint
{
    private const int SchemaVersion = 1;
    private static readonly JavaScriptSerializer Serializer = new JavaScriptSerializer();

    private static int Main(string[] args)
    {
        Console.InputEncoding = Encoding.UTF8;
        Console.OutputEncoding = new UTF8Encoding(false);
        if (args.Length != 0)
        {
            Console.Error.WriteLine("usage: peekaboo-print (reads one line-JSON request on stdin)");
            return 2;
        }
        try
        {
            string line = Console.In.ReadLine();
            if (string.IsNullOrWhiteSpace(line))
            {
                throw new Exception("empty request");
            }
            object parsed = Serializer.DeserializeObject(line);
            var request = parsed as Dictionary<string, object>;
            if (request == null || AsInt(request, "schema_version", -1) != SchemaVersion)
            {
                throw new Exception("unsupported schema_version");
            }
            if (AsText(request, "op") != "print")
            {
                throw new Exception("unsupported op");
            }
            string imagePath = AsText(request, "image");
            if (string.IsNullOrEmpty(imagePath) || !File.Exists(imagePath))
            {
                throw new Exception("print image does not exist");
            }
            int width = AsInt(request, "width", 0);
            int height = AsInt(request, "height", 0);
            bool fit = request.ContainsKey("fit") && Convert.ToBoolean(request["fit"], CultureInfo.InvariantCulture);
            DateTime started = DateTime.UtcNow;

            using (Image image = Image.FromFile(imagePath))
            {
                var doc = new PrintDocument();
                doc.DocumentName = AsText(request, "title") ?? Path.GetFileName(imagePath);
                doc.DefaultPageSettings.Landscape = (width > 0 && height > 0) ? width >= height : image.Width >= image.Height;
                doc.PrintPage += delegate(object sender, PrintPageEventArgs e)
                {
                    DrawPrintPage(e, image, fit);
                };

                using (var dialog = new PrintDialog())
                {
                    dialog.Document = doc;
                    dialog.UseEXDialog = true;
                    dialog.AllowSomePages = false;
                    DialogResult result = dialog.ShowDialog();
                    if (result != DialogResult.OK)
                    {
                        Emit("cancelled", 0);
                        return 0;
                    }
                }
                doc.Print();
            }
            Emit("printed", (int)Math.Round((DateTime.UtcNow - started).TotalMilliseconds));
            return 0;
        }
        catch (Exception ex)
        {
            EmitError(ex.Message);
            return 1;
        }
    }

    /// Draws one page using the printer's selected paper/margins. 1:1 means
    /// one image pixel per 1/72 inch (matching the PDF print export).
    private static void DrawPrintPage(PrintPageEventArgs e, Image image, bool fit)
    {
        Graphics g = e.Graphics;
        Rectangle bounds = e.MarginBounds;
        // Printer GraphicsUnit.Display is 1/100 inch; one 72-DPI point is 100/72.
        float unit = 100.0f / 72.0f;
        float nativeW = image.Width * unit;
        float nativeH = image.Height * unit;
        float scale = fit
            ? Math.Min((float)bounds.Width / nativeW, (float)bounds.Height / nativeH)
            : 1.0f;
        float drawW = nativeW * scale;
        float drawH = nativeH * scale;
        float x = bounds.Left + (bounds.Width - drawW) / 2.0f;
        float y = bounds.Top + (bounds.Height - drawH) / 2.0f;

        g.CompositingQuality = CompositingQuality.HighQuality;
        g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        g.SmoothingMode = SmoothingMode.HighQuality;
        g.PixelOffsetMode = PixelOffsetMode.HighQuality;
        g.SetClip(bounds);
        g.DrawImage(image, x, y, drawW, drawH);
        e.HasMorePages = false;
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

    private static void Emit(string ev, int wallMs)
    {
        var line = new Dictionary<string, object>();
        line["schema_version"] = SchemaVersion;
        line["event"] = ev;
        if (wallMs > 0) { line["wall_ms"] = wallMs; }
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
}
