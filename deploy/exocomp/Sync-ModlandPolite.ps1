#!/usr/bin/env pwsh
#Requires -Version 7.0
<#
.SYNOPSIS
    Schaumgebremster, resumefähiger Modland-Downloader für alle von MOD4WIN abspielbaren Formate.
.DESCRIPTION
    Zweistufige, maximal serverfreundliche Strategie ohne Verzeichnis-Scraping:
      1. Liest einmalig den offiziellen Katalog `allmods.zip` (`allmods.txt`) und filtert strikt auf
         die von MOD4WIN unterstützten Tracker-Formate (~168.000 Dateien, ~69,6 GiB).
      2. Stufe 1 (0 Requests an modland.com): Streamt sequenziell (mit HTTP-Range-Resume auf 512-Byte-
         TAR-Blockgrenzen und Bandbreitendrossel) das Internet-Archive-Paket
         `2014.06.ftp.modland.com.tar` und extrahiert on-the-fly ausschließlich Dateien, deren Pfad
         und Dateigröße exakt dem aktuellen `allmods.txt`-Stand entsprechen (~80%+ Trefferquote).
      3. Stufe 2 (Delta-Sync für Post-2014-Neuzugänge): Lädt nur noch die fehlenden/aktualisierten
         Dateien streng seriell (Concurrency = 1, HTTP Keep-Alive, 300 ms Pause zwischen Dateien,
         <= 2 MiB/s) primär vom Mirror `ftp.amigascne.org` und nutzt `modland.com` (600 ms Pause +
         exponentielles Backoff bei 429/5xx) ausschließlich als Fallback bei 404.
#>
param(
    [string]$CorpusRoot     = '/mnt/nas/mod4win-regression/corpus',
    [int]$ArchiveRateKBps   = 15360,  # 15 MiB/s Deckel für Archive.org + NAS-Schonen
    [int]$MirrorDelayMs     = 300,    # Mindestens 300 ms Pause zwischen Einzeldateien (~3 req/s max)
    [int]$OriginDelayMs     = 650,    # 650 ms Pause falls Fallback auf modland.com greift
    [switch]$SkipArchiveTar
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$DestRoot   = Join-Path $CorpusRoot 'Modland'
$AllModsZip = Join-Path $CorpusRoot 'allmods.zip'
$StateFile  = Join-Path $CorpusRoot '_sync_state.json'
$StatusFile = Join-Path $CorpusRoot '_sync_status.json'

New-Item -ItemType Directory -Force -Path $CorpusRoot, $DestRoot | Out-Null

# Eingebetteter C#-Helfer für schnelles, speicherschonendes Streaming-TAR-Parsing & gedrosseltes Kopieren
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.IO;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Text;
using System.Threading;

public static class ModlandTarStreamer
{
    private static bool ReadExact(Stream s, byte[] buf, int count)
    {
        int off = 0;
        while (off < count)
        {
            int n = s.Read(buf, off, count - off);
            if (n <= 0) return false;
            off += n;
        }
        return true;
    }

    private static bool SkipExact(Stream s, byte[] scratch, long bytesToSkip, int rateKBps, ref long windowBytes, ref long windowStartTicks)
    {
        long rem = bytesToSkip;
        while (rem > 0)
        {
            int chunk = (int)Math.Min(rem, scratch.Length);
            int n = s.Read(scratch, 0, chunk);
            if (n <= 0) return false;
            rem -= n;
            Throttle(n, rateKBps, ref windowBytes, ref windowStartTicks);
        }
        return true;
    }

    private static void Throttle(int bytesRead, int rateKBps, ref long windowBytes, ref long windowStartTicks)
    {
        if (rateKBps <= 0) return;
        windowBytes += bytesRead;
        long maxBytesPerSec = (long)rateKBps * 1024L;
        if (windowBytes >= (maxBytesPerSec / 4))
        {
            long elapsedMs = (DateTime.UtcNow.Ticks - windowStartTicks) / TimeSpan.TicksPerMillisecond;
            long targetMs  = (windowBytes * 1000L) / maxBytesPerSec;
            if (targetMs > elapsedMs)
            {
                Thread.Sleep((int)Math.Min(targetMs - elapsedMs, 2000));
            }
            windowBytes = 0;
            windowStartTicks = DateTime.UtcNow.Ticks;
        }
    }

    private static long ParseTarOctalOrBinary(byte[] hdr, int offset, int length)
    {
        if ((hdr[offset] & 0x80) != 0)
        {
            long val = 0;
            for (int i = offset + 1; i < offset + length; i++)
                val = (val << 8) | hdr[i];
            return val;
        }
        int end = offset + length;
        int p = offset;
        while (p < end && (hdr[p] == 0 || hdr[p] == 32)) p++;
        long res = 0;
        while (p < end && hdr[p] >= (byte)'0' && hdr[p] <= (byte)'7')
        {
            res = (res << 3) + (hdr[p] - (byte)'0');
            p++;
        }
        return res;
    }

    private static string ReadNullTermLatin1(byte[] buf, int offset, int maxLen)
    {
        int len = 0;
        while (len < maxLen && buf[offset + len] != 0) len++;
        return Encoding.Latin1.GetString(buf, offset, len);
    }

    public static long StreamExtractMatching(
        string tarUrl,
        string destRoot,
        Dictionary<string, long> wantedSizes,
        ref long resumeOffset,
        int rateKBps,
        string statusPath,
        ref long extractedCount,
        ref long skippedExistingCount,
        ref long extractedBytes)
    {
        using var handler = new SocketsHttpHandler
        {
            AutomaticDecompression = System.Net.DecompressionMethods.None,
            ConnectTimeout = TimeSpan.FromSeconds(30),
            PooledConnectionLifetime = TimeSpan.FromMinutes(30)
        };
        using var client = new HttpClient(handler);
        client.Timeout = Timeout.InfiniteTimeSpan;
        client.DefaultRequestHeaders.UserAgent.ParseAdd("Mod4Win-ArchiveSync/1.0 (+https://github.com/trekkie22de/Mod4Win; polite single-stream)");

        using var req = new HttpRequestMessage(HttpMethod.Get, tarUrl);
        if (resumeOffset > 0)
        {
            req.Headers.Range = new RangeHeaderValue(resumeOffset, null);
        }

        using var resp = client.Send(req, HttpCompletionOption.ResponseHeadersRead);
        if (resumeOffset > 0 && resp.StatusCode != System.Net.HttpStatusCode.PartialContent)
        {
            throw new IOException("Server unterstuetzt keinen HTTP-Range-Resume: " + resp.StatusCode);
        }
        resp.EnsureSuccessStatusCode();

        using var netStream = resp.Content.ReadAsStream();
        byte[] hdr = new byte[512];
        byte[] scratch = new byte[65536];
        string pendingLongName = null;
        int zeroBlocks = 0;
        long windowBytes = 0;
        long windowStartTicks = DateTime.UtcNow.Ticks;
        DateTime lastStatusWrite = DateTime.UtcNow;

        const string TarPrefix = "ftp.modland.com/pub/modules/";

        while (true)
        {
            long entryStartOffset = resumeOffset;
            if (!ReadExact(netStream, hdr, 512))
            {
                return -1; // Unerwartetes Stream-Ende -> Aufrufer darf an entryStartOffset resumen
            }
            Throttle(512, rateKBps, ref windowBytes, ref windowStartTicks);

            bool allZero = true;
            for (int i = 0; i < 512; i++)
            {
                if (hdr[i] != 0) { allZero = false; break; }
            }
            if (allZero)
            {
                resumeOffset += 512;
                zeroBlocks++;
                if (zeroBlocks >= 2)
                {
                    return 0; // Sauberes TAR-Archiv-Ende erreicht!
                }
                continue;
            }
            zeroBlocks = 0;

            long size = ParseTarOctalOrBinary(hdr, 124, 12);
            byte typeFlag = hdr[156];
            long paddedSize = ((size + 511L) / 512L) * 512L;

            if (typeFlag == (byte)'L')
            {
                byte[] nameBytes = new byte[(int)size];
                if (!ReadExact(netStream, nameBytes, (int)size)) return -1;
                int pad = (int)(paddedSize - size);
                if (pad > 0 && !ReadExact(netStream, hdr, pad)) return -1;
                Throttle((int)paddedSize, rateKBps, ref windowBytes, ref windowStartTicks);
                int nLen = nameBytes.Length;
                while (nLen > 0 && nameBytes[nLen - 1] == 0) nLen--;
                pendingLongName = Encoding.Latin1.GetString(nameBytes, 0, nLen);
                resumeOffset = entryStartOffset + 512L + paddedSize;
                continue;
            }

            string fullName;
            if (pendingLongName != null)
            {
                fullName = pendingLongName;
                pendingLongName = null;
            }
            else
            {
                string name = ReadNullTermLatin1(hdr, 0, 100);
                string magic = ReadNullTermLatin1(hdr, 257, 6);
                string prefix = magic.StartsWith("ustar") ? ReadNullTermLatin1(hdr, 345, 155) : "";
                fullName = string.IsNullOrEmpty(prefix) ? name : (prefix + "/" + name);
            }

            bool isRegular = (typeFlag == 0 || typeFlag == (byte)'0');
            long expectedLen;
            if (isRegular && fullName.StartsWith(TarPrefix, StringComparison.Ordinal) &&
                wantedSizes.TryGetValue(fullName.Substring(TarPrefix.Length), out expectedLen) &&
                expectedLen == size)
            {
                string relPath = fullName.Substring(TarPrefix.Length);
                string localPath = Path.Combine(destRoot, relPath.Replace('/', Path.DirectorySeparatorChar));
                FileInfo fi = new FileInfo(localPath);
                if (fi.Exists && fi.Length == size)
                {
                    if (!SkipExact(netStream, scratch, paddedSize, rateKBps, ref windowBytes, ref windowStartTicks))
                        return -1;
                    skippedExistingCount++;
                }
                else
                {
                    long rem = size;
                    string tmpPath = localPath + ".part";
                    bool writeOk = false;
                    try
                    {
                        Directory.CreateDirectory(Path.GetDirectoryName(localPath));
                        using (var fs = new FileStream(tmpPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536))
                        {
                            while (rem > 0)
                            {
                                int chunk = (int)Math.Min(rem, scratch.Length);
                                int n = netStream.Read(scratch, 0, chunk);
                                if (n <= 0) return -1;
                                fs.Write(scratch, 0, n);
                                rem -= n;
                                Throttle(n, rateKBps, ref windowBytes, ref windowStartTicks);
                            }
                        }
                        writeOk = true;
                    }
                    catch (Exception ex)
                    {
                        Console.WriteLine($"[Warn] Konnte '{relPath}' nicht schreiben ({ex.Message}) – ueberspringe.");
                        try { if (File.Exists(tmpPath)) File.Delete(tmpPath); } catch {}
                        if (rem > 0 && !SkipExact(netStream, scratch, rem, rateKBps, ref windowBytes, ref windowStartTicks))
                            return -1;
                    }
                    long pad = paddedSize - size;
                    if (pad > 0 && !SkipExact(netStream, scratch, pad, rateKBps, ref windowBytes, ref windowStartTicks))
                        return -1;
                    if (writeOk)
                    {
                        try
                        {
                            File.Move(tmpPath, localPath, true);
                            extractedCount++;
                            extractedBytes += size;
                        }
                        catch
                        {
                            try { if (File.Exists(tmpPath)) File.Delete(tmpPath); } catch {}
                        }
                    }
                }
            }
            else
            {
                if (paddedSize > 0 && !SkipExact(netStream, scratch, paddedSize, rateKBps, ref windowBytes, ref windowStartTicks))
                    return -1;
            }

            resumeOffset = entryStartOffset + 512L + paddedSize;

            if ((DateTime.UtcNow - lastStatusWrite).TotalSeconds >= 15.0)
            {
                lastStatusWrite = DateTime.UtcNow;
                string json = string.Format(
                    "{{\"phase\":\"archive_org_tar\",\"tarOffsetGb\":{0:F2},\"extractedFiles\":{1},\"skippedExisting\":{2},\"extractedGiB\":{3:F2},\"updatedUtc\":\"{4:O}\"}}",
                    resumeOffset / 1073741824.0, extractedCount, skippedExistingCount, extractedBytes / 1073741824.0, DateTime.UtcNow);
                try { File.WriteAllText(statusPath, json); } catch {}
                Console.WriteLine($"[Archive.org TAR] Offset={resumeOffset / 1073741824.0:F2} GiB | Extrahiert={extractedCount} ({extractedBytes / 1073741824.0:F2} GiB) | BereitsDa={skippedExistingCount}");
            }
        }
    }
}
"@

# 1. Katalog allmods.zip sicherstellen (nur 1 einziger 5,5-MB-Abruf falls noch nicht vorhanden)
if (-not (Test-Path $AllModsZip) -or (Get-Item $AllModsZip).Length -lt 1000000) {
    Write-Host "[Init] Lade einmalig Katalog allmods.zip (5,5 MB) vom Mirror..." -ForegroundColor Cyan
    & curl -fsSL --retry 3 --max-time 60 -A 'Mod4Win-ArchiveSync/1.0 (polite catalog fetch)' `
        -o "$AllModsZip.part" 'https://ftp.amigascne.org/mirrors/ftp.modland.com/allmods.zip'
    if ($LASTEXITCODE -ne 0) {
        & curl -fsSL --retry 3 --max-time 60 -A 'Mod4Win-ArchiveSync/1.0 (polite catalog fetch)' `
            -o "$AllModsZip.part" 'https://modland.com/allmods.zip'
    }
    Move-Item -Force "$AllModsZip.part" $AllModsZip
}

# 2. Exakte Format-Whitelist für MOD4WIN (keine unspielbaren FM-/Konsolen-/ULT-/DMF-Formate!)
$AllowedFolders = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
foreach ($f in @(
    'Protracker',
    'Fasttracker 2',
    'Impulsetracker',
    'Screamtracker 3',
    'Fasttracker',
    'Soundtracker',
    'Soundtracker 2.6',
    'Multitracker',
    'Oktalyzer',
    'Screamtracker 2',
    'Composer 669',
    'Unis 669',
    'Octalyser',
    "His Master's Noise",
    'Pollytracker',
    'Chiptracker',
    'Digital Tracker MOD',
    'Audio Sculpture',
    'Startrekker FLT8',
    'Farandole Composer'
)) { [void]$AllowedFolders.Add($f) }

$AllowedExts = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
foreach ($x in @('.mod','.nst','.wow','.xm','.s3m','.stm','.mtm','.669','.far','.okt','.okta','.it','.umx')) {
    [void]$AllowedExts.Add($x)
}

Write-Host "[Catalog] Parse allmods.txt und baue exakte Ziel-Map auf..." -ForegroundColor Cyan
Add-Type -AssemblyName System.IO.Compression.FileSystem
$WantedSizes = [System.Collections.Generic.Dictionary[string, long]]::new([System.StringComparer]::Ordinal)
$WantedOrder = [System.Collections.Generic.List[string]]::new(180000)
$TotalCatalogBytes = 0L

$Zip = [System.IO.Compression.ZipFile]::OpenRead($AllModsZip)
try {
    $Sr = [System.IO.StreamReader]::new($Zip.Entries[0].Open(), [System.Text.Encoding]::Latin1)
    try {
        while ($null -ne ($Line = $Sr.ReadLine())) {
            $Tab = $Line.IndexOf([char]9)
            if ($Tab -le 0) { continue }
            $Sz  = [long]::Parse($Line.Substring(0, $Tab))
            $Rel = $Line.Substring($Tab + 1)
            $Slash = $Rel.IndexOf('/')
            if ($Slash -le 0) { continue }
            $Folder = $Rel.Substring(0, $Slash)
            if (-not $AllowedFolders.Contains($Folder)) { continue }
            $Dot = $Rel.LastIndexOf('.')
            if ($Dot -le $Slash) { continue }
            $Ext = $Rel.Substring($Dot)
            if (-not $AllowedExts.Contains($Ext)) { continue }

            $WantedSizes[$Rel] = $Sz
            $WantedOrder.Add($Rel)
            $TotalCatalogBytes += $Sz
        }
    } finally {
        $Sr.Dispose()
    }
} finally {
    $Zip.Dispose()
}

Write-Host ("[Catalog] {0:N0} relevante Module ausgewählt ({1:N2} GiB gesamt)." -f $WantedOrder.Count, ($TotalCatalogBytes / 1073741824.0)) -ForegroundColor Green

# Persistenter Resume-State laden
$State = @{
    tarCompleted = $false
    tarOffset    = 0L
    extracted    = 0L
    extractedBytes = 0L
}
if (Test-Path $StateFile) {
    try {
        $Loaded = Get-Content -LiteralPath $StateFile -Raw | ConvertFrom-Json
        $State.tarCompleted   = [bool]$Loaded.tarCompleted
        $State.tarOffset      = [long]$Loaded.tarOffset
        $State.extracted      = [long]$Loaded.extracted
        $State.extractedBytes = [long]$Loaded.extractedBytes
    } catch {}
}

# 3. STUFE 1: Sequenzieller Archive.org TAR-Stream (0 Last für Modland!)
if ((-not $SkipArchiveTar) -and (-not $State.tarCompleted)) {
    $TarUrl = 'https://archive.org/download/ftp.modland.com/2014.06.ftp.modland.com.tar'
    Write-Host "[Stufe 1] Starte gedrosselten Archive.org-TAR-Stream ab Offset $($State.tarOffset) Bytes ($ArchiveRateKBps KiB/s)..." -ForegroundColor Cyan

    [long]$Offset   = $State.tarOffset
    [long]$ExtCnt   = $State.extracted
    [long]$SkipCnt  = 0L
    [long]$ExtBytes = $State.extractedBytes

    while ($true) {
        try {
            $Rc = [ModlandTarStreamer]::StreamExtractMatching(
                $TarUrl, $DestRoot, $WantedSizes,
                [ref]$Offset, $ArchiveRateKBps, $StatusFile,
                [ref]$ExtCnt, [ref]$SkipCnt, [ref]$ExtBytes
            )
            $State.tarOffset      = $Offset
            $State.extracted      = $ExtCnt
            $State.extractedBytes = $ExtBytes
            if ($Rc -eq 0) {
                $State.tarCompleted = $true
                $State | ConvertTo-Json | Set-Content -LiteralPath $StateFile -Encoding utf8
                Write-Host "[Stufe 1] Archive.org-TAR vollständig ausgewertet! Extrahiert: $ExtCnt Dateien ($([Math]::Round($ExtBytes/1073741824.0, 2)) GiB)." -ForegroundColor Green
                break
            }
            $State | ConvertTo-Json | Set-Content -LiteralPath $StateFile -Encoding utf8
            Write-Host "[Stufe 1] Stream-Unterbrechung bei Offset $Offset – warte 15s vor HTTP-Range-Resume..." -ForegroundColor Yellow
            Start-Sleep -Seconds 15
        } catch {
            $State.tarOffset      = $Offset
            $State.extracted      = $ExtCnt
            $State.extractedBytes = $ExtBytes
            $State | ConvertTo-Json | Set-Content -LiteralPath $StateFile -Encoding utf8
            Write-Host "[Stufe 1] Fehler ($($_.Exception.Message)) bei Offset $Offset – warte 25s vor Resume..." -ForegroundColor Yellow
            Start-Sleep -Seconds 25
        }
    }
}

# 4. STUFE 2: Höflicher, streng serieller Mirror-Delta-Sync (1 Keep-Alive HttpClient, >=300ms Pause)
Write-Host "[Stufe 2] Prüfe fehlende Post-2014-Module für sanften Mirror-Delta-Sync..." -ForegroundColor Cyan

$Handler = [System.Net.Http.SocketsHttpHandler]::new()
$Handler.PooledConnectionLifetime = [TimeSpan]::FromMinutes(20)
$Handler.MaxConnectionsPerServer  = 1
$Client  = [System.Net.Http.HttpClient]::new($Handler)
$Client.Timeout = [TimeSpan]::FromSeconds(120)
$Client.DefaultRequestHeaders.UserAgent.ParseAdd('Mod4Win-ArchiveSync/1.0 (+https://github.com/trekkie22de/Mod4Win; single-connection polite sync)')

$MirrorBase = 'https://ftp.amigascne.org/mirrors/ftp.modland.com/pub/modules'
$OriginBase = 'https://modland.com/pub/modules'

function ConvertTo-EncodedModlandPath([string]$Rel) {
    $Segs = $Rel -split '/'
    $Enc  = foreach ($s in $Segs) {
        # Bytes sind in allmods.txt ISO-8859-1 -> Prozent-Kodierung auf Rohbyte-Basis!
        $Bytes = [System.Text.Encoding]::Latin1.GetBytes($s)
        $Sb = [System.Text.StringBuilder]::new($Bytes.Length * 3)
        foreach ($b in $Bytes) {
            if (($b -ge 0x30 -and $b -le 0x39) -or
                ($b -ge 0x41 -and $b -le 0x5A) -or
                ($b -ge 0x61 -and $b -le 0x7A) -or
                $b -eq 0x2D -or $b -eq 0x2E -or $b -eq 0x5F -or $b -eq 0x7E) {
                [void]$Sb.Append([char]$b)
            } else {
                [void]$Sb.AppendFormat('%{0:X2}', $b)
            }
        }
        $Sb.ToString()
    }
    return ($Enc -join '/')
}

$PresentCnt   = 0L
$DeltaDlCnt   = 0L
$DeltaDlBytes = 0L
$DeltaFailCnt = 0L
$Idx          = 0L
$TotalFiles   = [long]$WantedOrder.Count
$LastLogUtc   = [DateTime]::UtcNow

foreach ($Rel in $WantedOrder) {
    $Idx++
    $ExpectedLen = $WantedSizes[$Rel]
    $LocalPath   = Join-Path $DestRoot ($Rel -replace '/', [System.IO.Path]::DirectorySeparatorChar)

    if ([System.IO.File]::Exists($LocalPath)) {
        $Fi = [System.IO.FileInfo]::new($LocalPath)
        if ($Fi.Length -eq $ExpectedLen) {
            $PresentCnt++
            if (([DateTime]::UtcNow - $LastLogUtc).TotalSeconds -ge 20.0) {
                $LastLogUtc = [DateTime]::UtcNow
                $StatusObj = @{
                    phase        = 'mirror_delta'
                    checked      = $Idx
                    total        = $TotalFiles
                    alreadyThere = $PresentCnt
                    deltaFetched = $DeltaDlCnt
                    deltaGiB     = [Math]::Round($DeltaDlBytes / 1073741824.0, 3)
                    deltaErrors  = $DeltaFailCnt
                    updatedUtc   = ([DateTime]::UtcNow.ToString('O'))
                }
                $StatusObj | ConvertTo-Json | Set-Content -LiteralPath $StatusFile -Encoding utf8
            }
            continue
        }
    }

    $EncPath = ConvertTo-EncodedModlandPath $Rel
    $ParentDir = [System.IO.Path]::GetDirectoryName($LocalPath)
    try {
        [void][System.IO.Directory]::CreateDirectory($ParentDir)
    } catch {
        $DeltaFailCnt++
        continue
    }
    $TmpPath = "$LocalPath.part"

    $Downloaded = $false
    $UsedOrigin = $false

    foreach ($Base in @($MirrorBase, $OriginBase)) {
        if ($Base -eq $OriginBase) { $UsedOrigin = $true }
        $Url = "$Base/$EncPath"
        $BackoffSec = 20

        for ($Attempt = 1; $Attempt -le 3; $Attempt++) {
            try {
                $Resp = $Client.GetAsync($Url, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
                try {
                    $Code = [int]$Resp.StatusCode
                    if ($Code -eq 404) {
                        break # Auf Mirror noch nicht gesynct -> nächsten Server probieren
                    }
                    if ($Code -eq 429 -or $Code -ge 500) {
                        Write-Host "[Backoff] HTTP $Code bei $Base – pausiere ${BackoffSec}s..." -ForegroundColor Yellow
                        Start-Sleep -Seconds $BackoffSec
                        $BackoffSec = [Math]::Min($BackoffSec * 2, 300)
                        continue
                    }
                    $Resp.EnsureSuccessStatusCode() | Out-Null

                    $InStream = $Resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
                    try {
                        $Fs = [System.IO.FileStream]::new($TmpPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None, 65536)
                        try {
                            $Buf = [byte[]]::new(32768)
                            while (($Read = $InStream.Read($Buf, 0, $Buf.Length)) -gt 0) {
                                $Fs.Write($Buf, 0, $Read)
                                # Sanfte Drossel ~2 MiB/s (16 ms pro 32 KiB)
                                Start-Sleep -Milliseconds 15
                            }
                        } finally {
                            $Fs.Dispose()
                        }
                    } finally {
                        $InStream.Dispose()
                    }

                    Move-Item -Force -LiteralPath $TmpPath -Destination $LocalPath
                    $Downloaded = $true
                    $DeltaDlCnt++
                    $DeltaDlBytes += (Get-Item -LiteralPath $LocalPath).Length
                    break
                } finally {
                    $Resp.Dispose()
                }
            } catch {
                Start-Sleep -Seconds $BackoffSec
                $BackoffSec = [Math]::Min($BackoffSec * 2, 180)
            }
        }
        if ($Downloaded) { break }
    }

    if (-not $Downloaded) {
        $DeltaFailCnt++
        Remove-Item -Force -LiteralPath $TmpPath -ErrorAction SilentlyContinue
        Write-Host "[Skip/404] Konnte '$Rel' nicht abrufen." -ForegroundColor DarkYellow
    }

    # Höfliche Pause nach jedem einzelnen Datei-Abruf
    if ($UsedOrigin) {
        Start-Sleep -Milliseconds $OriginDelayMs
    } else {
        Start-Sleep -Milliseconds $MirrorDelayMs
    }

    if (([DateTime]::UtcNow - $LastLogUtc).TotalSeconds -ge 20.0) {
        $LastLogUtc = [DateTime]::UtcNow
        $StatusObj = @{
            phase        = 'mirror_delta'
            checked      = $Idx
            total        = $TotalFiles
            alreadyThere = $PresentCnt
            deltaFetched = $DeltaDlCnt
            deltaGiB     = [Math]::Round($DeltaDlBytes / 1073741824.0, 3)
            deltaErrors  = $DeltaFailCnt
            updatedUtc   = ([DateTime]::UtcNow.ToString('O'))
        }
        $StatusObj | ConvertTo-Json | Set-Content -LiteralPath $StatusFile -Encoding utf8
        Write-Host ("[{0:N0}/{1:N0}] Vorhanden={2:N0} | DeltaGeladen={3:N0} ({4:N2} GiB) | Offen/404={5}" -f $Idx, $TotalFiles, $PresentCnt, $DeltaDlCnt, ($DeltaDlBytes / 1073741824.0), $DeltaFailCnt)
    }
}

$FinalStatus = @{
    phase        = 'completed'
    checked      = $TotalFiles
    total        = $TotalFiles
    alreadyThere = $PresentCnt
    deltaFetched = $DeltaDlCnt
    deltaGiB     = [Math]::Round($DeltaDlBytes / 1073741824.0, 3)
    deltaErrors  = $DeltaFailCnt
    updatedUtc   = ([DateTime]::UtcNow.ToString('O'))
}
$FinalStatus | ConvertTo-Json | Set-Content -LiteralPath $StatusFile -Encoding utf8
Write-Host "`n[FERTIG] Komplette relevante Modland-Sammlung synchronisiert ($TotalFiles Dateien)!" -ForegroundColor Green
