# Generates assets/apptime.ico (multi-size, 32bpp) for AppTimeTracker.
# Design mirrors the tray glyph drawn in src/ui/win32.rs: blue disk + white clock hands.
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\gen_icon.ps1 [-Out <path>]
param(
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrEmpty($Out)) { $Out = Join-Path $root 'assets\apptime.ico' }
$Out = [IO.Path]::GetFullPath($Out)
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Out) | Out-Null

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;

public static class AppTimeIconGen
{
    static bool InCircle(double x, double y, double cx, double cy, double r)
    {
        double dx = x - cx, dy = y - cy;
        return dx * dx + dy * dy <= r * r;
    }

    // signed distance-ish test for a rounded segment from A to B with half width hw
    static bool InSegment(double x, double y, double ax, double ay, double bx, double by, double hw)
    {
        double vx = bx - ax, vy = by - ay;
        double wx = x - ax, wy = y - ay;
        double len2 = vx * vx + vy * vy;
        double t = len2 <= 0 ? 0 : (wx * vx + wy * vy) / len2;
        if (t < 0) t = 0; else if (t > 1) t = 1;
        double px = ax + t * vx, py = ay + t * vy;
        double dx = x - px, dy = y - py;
        return dx * dx + dy * dy <= hw * hw;
    }

    // returns BGRA bytes (top-down rows)
    public static byte[] Render(int size)
    {
        int ss = 4;
        var buf = new byte[size * size * 4];
        double cx = (size - 1) / 2.0, cy = (size - 1) / 2.0;
        double radius = size * 0.48;
        double hwMin = size * 0.055;
        double hwHour = size * 0.062;
        double hwDot = radius * 0.13;
        // minute hand: 12 o'clock, hour hand: ~2 o'clock
        double minEndX = cx, minEndY = cy - radius * 0.64;
        double hourEndX = cx + radius * 0.44, hourEndY = cy - radius * 0.26;
        for (int y = 0; y < size; y++)
        {
            for (int x = 0; x < size; x++)
            {
                double cover = 0, white = 0;
                for (int sy = 0; sy < ss; sy++)
                {
                    for (int sx = 0; sx < ss; sx++)
                    {
                        double px = x + (sx + 0.5) / ss;
                        double py = y + (sy + 0.5) / ss;
                        if (!InCircle(px, py, cx, cy, radius)) continue;
                        cover += 1;
                        bool hand = InCircle(px, py, cx, cy, hwDot)
                            || InSegment(px, py, cx, cy, minEndX, minEndY, hwMin)
                            || InSegment(px, py, cx, cy, hourEndX, hourEndY, hwHour);
                        if (hand) white += 1;
                    }
                }
                double n = ss * ss;
                double a = cover / n;
                if (a <= 0) continue;
                double w = white / cover; // fraction of covered area that is white
                double r = 59 + (255 - 59) * w;
                double g = 130 + (255 - 130) * w;
                double b = 246 + (255 - 246) * w;
                int i = (y * size + x) * 4;
                buf[i + 0] = (byte)Math.Round(b);
                buf[i + 1] = (byte)Math.Round(g);
                buf[i + 2] = (byte)Math.Round(r);
                buf[i + 3] = (byte)Math.Round(a * 255.0);
            }
        }
        return buf;
    }

    static byte[] BmpEntry(int size, byte[] bgra)
    {
        var ms = new MemoryStream();
        var bw = new BinaryWriter(ms);
        bw.Write((int)40);
        bw.Write((int)size);
        bw.Write((int)(size * 2));
        bw.Write((short)1);
        bw.Write((short)32);
        bw.Write((int)0);
        int andStride = ((size + 31) / 32) * 4;
        int xorSize = size * size * 4;
        bw.Write((int)(xorSize + andStride * size));
        bw.Write((int)0); bw.Write((int)0); bw.Write((int)0); bw.Write((int)0);
        // bottom-up XOR
        for (int y = size - 1; y >= 0; y--)
            bw.Write(bgra, y * size * 4, size * 4);
        // AND mask: fully transparent pixels -> 1 bit set (not required for 32bpp but kept valid)
        for (int y = size - 1; y >= 0; y--)
        {
            byte[] row = new byte[andStride];
            for (int x = 0; x < size; x++)
            {
                byte alpha = bgra[(y * size + x) * 4 + 3];
                if (alpha == 0)
                    row[x / 8] |= (byte)(0x80 >> (x % 8));
            }
            bw.Write(row);
        }
        bw.Flush();
        return ms.ToArray();
    }

    static byte[] PngEntry(int size, byte[] bgra)
    {
        using (var bmp = new Bitmap(size, size, PixelFormat.Format32bppArgb))
        {
            var rect = new Rectangle(0, 0, size, size);
            var data = bmp.LockBits(rect, ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
            // GDI+ Format32bppArgb is BGRA in memory, top-down when stride > 0
            for (int y = 0; y < size; y++)
                System.Runtime.InteropServices.Marshal.Copy(bgra, y * size * 4, data.Scan0 + y * data.Stride, size * 4);
            bmp.UnlockBits(data);
            using (var ms = new MemoryStream())
            {
                bmp.Save(ms, ImageFormat.Png);
                return ms.ToArray();
            }
        }
    }

    public static void WriteIco(string path, int[] sizes)
    {
        var entries = new List<byte[]>();
        foreach (int s in sizes)
        {
            byte[] pix = Render(s);
            entries.Add(s >= 256 ? PngEntry(s, pix) : BmpEntry(s, pix));
        }
        using (var fs = new FileStream(path, FileMode.Create, FileAccess.Write))
        using (var bw = new BinaryWriter(fs))
        {
            bw.Write((short)0);
            bw.Write((short)1);
            bw.Write((short)sizes.Length);
            int offset = 6 + 16 * sizes.Length;
            for (int i = 0; i < sizes.Length; i++)
            {
                int s = sizes[i];
                bw.Write((byte)(s >= 256 ? 0 : s));
                bw.Write((byte)(s >= 256 ? 0 : s));
                bw.Write((byte)0);
                bw.Write((byte)0);
                bw.Write((short)1);
                bw.Write((short)32);
                bw.Write((int)entries[i].Length);
                bw.Write((int)offset);
                offset += entries[i].Length;
            }
            foreach (var e in entries) bw.Write(e);
        }
    }
}
'@

$sizes = @(16, 24, 32, 48, 64, 128, 256)
[AppTimeIconGen]::WriteIco($Out, $sizes)
Write-Output ("wrote {0} ({1} bytes)" -f $Out, (Get-Item -LiteralPath $Out).Length)
