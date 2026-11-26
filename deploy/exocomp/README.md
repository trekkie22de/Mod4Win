# Exocomp / ExocompA2 – 16-Bit MOD4WIN Regression-Test-Worker (`192.168.10.19` / `.10.29`)

Hochdurchsatz-Regression-Test-Umgebung für **Exocomp** (`root@192.168.10.19`, Rocky Linux 10.2 LXC, 10 vCPUs, 16 GiB RAM) sowie **ExocompA2** (`root@192.168.10.29`, Bare-Metal Ryzen 9 8945HX, 16C/32T), um das originale **16-Bit `MOD4WIN.EXE` v2.40 Beta** (`MOD4WIN_IDO0..3.EXE` + DPMI `PLAYER32.DLL`) im großen Maßstab (z. B. komplette Modland-/Aminet-Sammlungen) Sample-exakt (`0 LSB`) gegen den 64-Bit-Rust-Port zu prüfen.

## Architektur & Ressourcen-Koexistenz

1. **Sauberer Host durch Rootful Podman-Container (`localhost/mod4win-reg-worker:latest`):**
   - Da RHEL/Rocky Linux 10 keine `.i686`-Multilib-Pakete mehr mitliefert, laufen `wine32` (`winevdm.exe.so`), ein einzelner Headless-`Xvfb :99`-X-Server, `ffmpeg` (für `.IT`/`.UMX`) und das gegen glibc 2.28 gebaute `mod4win-diff` gemeinsam in **einem** langlebigen Debian-Bookworm-Container.
   - Kein Container-Start-Overhead pro Datei: `mod4win-diff` spawnt alle Worker direkt innerhalb des Containers (`fork+exec < 2 ms`).
2. **Slim-Wine-Worker + 1-ms-Win16-Timer-Entdrosselung (100 % CPU-Sättigung bei ~37 MiB/Worker):**
   - **Win16-Timer-Entdrosselung (`patcher.rs`):** Der Auto-Patcher reduziert die drei künstlichen GUI-/Task-Schlafintervalle in `MOD4WIN.EXE` (`SetTimer 125 ms -> 1 ms`, `TimeSetEvent 20/20 ms -> 1/1 ms` inkl. dynamischer Neu-Berechnung der 16-Bit-Selbsttest-Prüfsumme bei `0x059EC0`) und `PLAYER32.DLL` (`timeSetEvent 30/5 ms -> 1/1 ms`). Dadurch rendert jeder einzelne 16-Bit-Worker **7,4× bis 10,1× schneller** bei nachgewiesen **100 % Bit-identischer WAV-Ausgabe** (`SHA-256`-identisch).
   - **Slim-Wine-Prozessmodell (`batch_runner.rs`):** Pro Worker werden über `WINEDLLOVERRIDES` sechs unbenötigte Wine-Hintergrund-Daemons (`services.exe`, `2× winedevice.exe`, `plugplay.exe`, `rpcss.exe`, `svchost.exe`) abgeschaltet; lediglich `wineserver` + `explorer.exe` (für X11-Top-Level-Fenster auf `Xvfb :99`) bleiben warm aktiv. Das senkt den RAM-Bedarf von **~130 MiB auf ~30–38 MiB pro Worker** (inkl. `/dev/shm`-Prefix).
   - **Automatischer Sweet Spot (`m4w-batch`):** Bereits **`2,0×` Worker pro logischer CPU** (`20` Worker auf `Exocomp` bei `~1,6 GiB` Gesamt-RAM bzw. `64` Worker auf `ExocompA2` bei `~3,5 GiB` Gesamt-RAM) lasten alle CPU-Kerne dauerhaft zu **100 %** aus.
   - Jeder Worker `W0..Wn` erhält in `/dev/shm/m4w_work` ein eigenes, per Hardlink/Symlink geklontes `WINEPREFIX` (`pfx_W<id>`), einen eigenen persistenten `wineserver -p60`, eigene 8.3-DOS-Laufwerke (`M:\` & `R:\`) sowie eine private `MOD4WIN.INI` und `MOD4WIN.PKS`.
   - Dadurch entfällt jegliche `Win16Mutex`-, Registry- oder `MOD4WIN.PKS`-Serialisierung; `Xvfb` läuft mit `-maxclients 2048` und Podmans `--init` (`catatonit`) erntet verwaiste Wine-Subprozesse laufend ab.
   - Der Linux-CPU-Watchdog aggregiert die CPU-Ticks über Prozessgruppe **und** Worker-Tag (`M4W_WTAG=P<pid>_W<id>`), sodass auch vom `wineserver` entkoppelte `winevdm.exe`-Prozesse während langer PeakSearch-Läufe exakt erfasst werden.
3. **Nahtlose Koexistenz mit `vt-worker-daemon.service` (Video-Transcoding):**
   - `vt-worker-daemon.service` läuft dauerhaft mit `Nice=10`, `CPUWeight=25` und `IOSchedulingClass=best-effort` (`Priority=6`).
   - Der MOD4WIN-Batch-Container startet mit normaler Gewichtung (`--cpu-shares=1024` / `CPUWeight=100`). Der Linux cgroup-v2 EEVDF-Scheduler teilt dem Regression-Test während eines Laufs automatisch ~80 % der CPU-Zeit zu und gibt in der Millisekunde nach Ende des Laufs wieder 100 % aller 16 Kerne an `HandBrakeCLI` zurück – ohne Pause-Signale, ohne Service-Restarts und ohne abgebrochene Encodes.

## Erforderliche 16-Bit INI-Einstellungen (Referenz)

Auf Linux/Wine erzeugt `mod4win-diff --batch-diff` diese Konfiguration für jeden Worker (`m4w_W<id>/MOD4WIN.INI`, `drive_c/windows/MOD4WIN.INI` und `drive_c/windows/win.ini`) vollautomatisch. Bei manuellen Einzel-Referenzläufen (z. B. unter Windows/`otvdm`) müssen folgende Werte gesetzt sein, damit keine modalen Dialoge blockieren:

```ini
; --- MOD4WIN.INI ---
[State]
PlayOnLoad=1
StateSaver=0
AskHD=0
HDPath=R:\
AskExtensions=0
ForceExtensions=0
LOG_ERRORS=0

[Playing Device]
DeviceID=-2
DeviceName=Direct To Disk Recording

[Sampling]
SampleRate=44100
BitsPerSample=16
Channels=2
Surround=0
PreAmplification=30
OverSampling=3
EnablePanning=1
Clipping=1

; --- WIN.INI ---
[Player32]
UseHardware=0
PALTiming=0
PeakSearch=1
ShowPeakSearch=0
ExactPeakSearch=1
```

## Verzeichnislayout auf Exocomp

- `/opt/Mod4Win-Worker/bin/mod4win-diff` – 64-Bit Rust Batch-Diff-Engine (`--features diff-suite`)
- `/opt/Mod4Win-Worker/bin/Invoke-Mod4WinBatch.ps1` (Symlink `/usr/local/bin/m4w-batch`) – CLI-Steuerung
- `/opt/Mod4Win-Worker/orig_bin/` – Originale 16-Bit `MOD4WIN.EXE`, `MOD4WIN_IDO0..3.EXE`, `PLAYER32.DLL`, `MOD4WIN.INI`
- `/mnt/mods/` – Read-Only NFSv4.2-Mount von `voyager.berilia.net:/samba/Audio/MOD_MID_SID/MOD` (inkl. `Modland/`, `MOD`–`Mod6`, `XM`, `S3M`, `669`, `Stm`)
- `/mnt/nas/mod4win-regression/results/<lauf>/` – Ergebnisse (`pass/`, `fail/`, `timeout/`, `logs/_ALL_MISMATCHES.log`, `wav/`, `mods/`)

## Bedienung

### 1. Worker von Daystrom aus installieren oder aktualisieren

```powershell
# Auf dem dauerhaft laufenden LXC Exocomp (Standard):
pwsh -NoProfile -File /mnt/targets/Data/Mod4Win/deploy/exocomp/Install-ExocompWorker.ps1 -BuildBinary

# Oder auf Bare-Metal ExocompA2 (Ryzen 9 8945HX):
pwsh -NoProfile -File /mnt/targets/Data/Mod4Win/deploy/exocomp/Install-ExocompWorker.ps1 -RemoteHost 'root@192.168.10.29'
```

### 2. Batch-Lauf starten (direkt lokal oder per SSH)

Synchron mit Live-Ausgabe (wählt automatisch `~2,2× vCPUs` Worker und `88 %` Host-RAM-Limit):

```powershell
ssh root@192.168.10.19 "m4w-batch /mnt/mods/MOD"
```

Als abgekoppelter Hintergrund-Job (`-Detach`) für den kompletten Voyager-Korpus (~11.800 Dateien inkl. `Modland`):

```powershell
ssh root@192.168.10.19 "m4w-batch /mnt/mods -ResultPath /mnt/nas/mod4win-regression/results/voyager_full -Detach"
```

> **Hinweis zu Dateinamen:** Sowohl PC-Endungen (`.mod`, `.nst`, `.xm`, `.s3m`, `.mtm`, `.669`, `.ult`, `.far`, `.stm`, `.okt`, `.okta`, `.wow`, `.it`, `.umx`) als auch Amiga-/Modland-Präfixnamen (`mod.<titel>`, `okt.<titel>`, …) werden automatisch erkannt. Bereits geprüfte Module in `pass/`, `fail/` oder `timeout/` werden bei Fortsetzungsläufen automatisch übersprungen (`SKIP`), sofern nicht `-RetryFails` oder `-RetryTimeouts` angegeben wird.

### 3. Status prüfen / Logs verfolgen / Stoppen

```powershell
# Zählerstand (PASS / FAIL / TIMEOUT) + letzte Logzeilen anzeigen
ssh root@192.168.10.19 "m4w-batch -Status"

# Live-Stream eines laufenden Hintergrund-Batches
ssh root@192.168.10.19 "podman logs -f m4w-reg-batch"

# Geordneten Abbruch auslösen (bereits geschriebene Ergebnisse bleiben erhalten)
ssh root@192.168.10.19 "m4w-batch -Stop"
```
