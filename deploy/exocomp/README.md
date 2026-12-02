# ExocompA2 – Dedizierter 16-Bit MOD4WIN Regression-Test-Worker (`192.168.10.29`)

Hochdurchsatz-Regression-Test-Umgebung für den dedizierten On-Demand Bare-Metal-Host **ExocompA2** (`root@192.168.10.29`, Minisforum MS-A2, AMD Ryzen 9 8945HX `16C/32T`, `16 GB` DDR5, 2× NVMe inkl. lokalem Scratch-XFS `/mnt/scratch`, schaltbar via Shelly `http://192.168.11.27`), um das originale **16-Bit `MOD4WIN.EXE` v2.40 Beta** (`MOD4WIN_IDO0..3.EXE` + DPMI `PLAYER32.DLL`) im großen Maßstab (z. B. `168.003` Module aus Modland) Sample-exakt (`0 LSB`) gegen den 64-Bit-Rust-Port zu prüfen.

> **Wichtige Betriebsinvariante:** Sämtliche `Mod4Win`-Massenläufe und Wine-Stresstests laufen **ausschließlich** auf dem dedizierten Bare-Metal-Host `ExocompA2` (`192.168.10.29`) – niemals auf dem LXC-Container `Exocomp` (`192.168.10.19` auf `ds9-ops`).

## Architektur & Dauerstabilität

1. **Sauberer Host durch Rootful Podman-Container (`localhost/mod4win-reg-worker:latest`):**
   - Da RHEL/Rocky Linux 10 keine `.i686`-Multilib-Pakete mehr mitliefert, laufen `wine32` (`winevdm.exe.so`), ein einzelner Headless-`Xvfb :99`-X-Server (`-noreset` + Auto-Respawn-Supervisor in `m4w-container-entry.sh`), `ffmpeg` (für `.IT`/`.UMX`) und das gegen glibc 2.28 gebaute `mod4win-diff` gemeinsam in **einem** langlebigen Debian-Bookworm-Container.
   - Kein Container-Start-Overhead pro Datei: `mod4win-diff` spawnt alle Worker direkt innerhalb des Containers (`fork+exec < 2 ms`).
2. **Automatischer Zen-4-SRSO-LDT-Schutz (`smt/control = off`):**
   - Unter Rocky Linux 10 (`Kernel 6.12.x`) kann massiver paralleler 16-Bit-LDT-Churn (`modify_ldt` / `__do_fast_syscall_32` via `winevdm.exe`) bei aktivem SMT einen `#PF 0x0011`-Race in `srso_alias_safe_ret` zwischen SMT-Sibling-Threads auslösen.
   - `Invoke-Mod4WinBatch.ps1` (`m4w-batch`) setzt daher auf Bare-Metal mit Kernel `6.12.x` automatisch `/sys/devices/system/cpu/smt/control = off` (sofern nicht `-KeepSmt` übergeben wird). Damit laufen alle 16 physischen Zen-4-Kerne über >31,5 Stunden Dauerlast mit **0 Reboots** bei sparsamen `~50–54 W`.
3. **Slim-Wine-Worker + 1-ms-Win16-Timer-Entdrosselung + `O(1)`-NVMe-Resume:**
   - **Win16-Timer-Entdrosselung (`patcher.rs`):** Der Auto-Patcher reduziert die drei künstlichen GUI-/Task-Schlafintervalle in `MOD4WIN.EXE` (`SetTimer 125 ms -> 1 ms`, `TimeSetEvent 20/20 ms -> 1/1 ms` inkl. dynamischer Neu-Berechnung der 16-Bit-Selbsttest-Prüfsumme bei `0x059EC0`) und `PLAYER32.DLL` (`timeSetEvent 30/5 ms -> 1/1 ms`). Dadurch rendert jeder einzelne 16-Bit-Worker **7,4× bis 10,1× schneller** bei nachgewiesen **100 % Bit-identischer WAV-Ausgabe** (`SHA-256`-identisch).
   - **Slim-Wine-Prozessmodell (`batch_runner.rs`):** Pro Worker werden über `WINEDLLOVERRIDES` sechs unbenötigte Wine-Hintergrund-Daemons (`services.exe`, `2× winedevice.exe`, `plugplay.exe`, `rpcss.exe`, `svchost.exe`) abgeschaltet; lediglich `wineserver` + `explorer.exe` (für X11-Top-Level-Fenster auf `Xvfb :99`) bleiben warm aktiv. Das senkt den RAM-Bedarf von **~130 MiB auf ~30–38 MiB pro Worker** (inkl. `/dev/shm`-Prefix).
   - **`O(1)`-Resume & Lokaler Scratch-Speicher (`/mnt/scratch`):** `mod4win-diff` legt beim ersten Start `_corpus_files.cache` im Ergebnisordner an und gleicht bereits vorhandene Reports (`pass/`, `fail/`, `timeout/`) vorab im RAM ab, sodass Fortsetzungsläufe selbst bei `>100.000` Modulen ohne NFS-Reads in `< 0,2 s` anlaufen.
   - **Automatischer Sweet Spot (`m4w-batch`):** Bei deaktiviertem SMT wählt `m4w-batch` automatisch `3×` physische Kerne (`48` Worker auf `16` Zen-4-Kernen, sonst `2×` logische CPUs) unter Einhaltung der `88 %`-Host-RAM-Schutzgrenze.
   - Jeder Worker `W0..Wn` erhält in `/dev/shm/m4w_work` ein eigenes, per Hardlink/Symlink geklontes `WINEPREFIX` (`pfx_W<id>`), einen eigenen persistenten `wineserver -p60`, eigene 8.3-DOS-Laufwerke (`M:\` & `R:\`) sowie eine private `MOD4WIN.INI` und `MOD4WIN.PKS`.
   - Der Linux-CPU-Watchdog aggregiert die CPU-Ticks über Prozessgruppe **und** Worker-Tag (`M4W_WTAG=P<pid>_W<id>`), sodass auch vom `wineserver` entkoppelte `winevdm.exe`-Prozesse während langer PeakSearch-Läufe exakt erfasst werden.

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

## Verzeichnislayout auf ExocompA2 (`192.168.10.29`)

- `/opt/Mod4Win-Worker/bin/mod4win-diff` – 64-Bit Rust Batch-Diff-Engine (`--features diff-suite`)
- `/opt/Mod4Win-Worker/bin/Invoke-Mod4WinBatch.ps1` (Symlink `/usr/local/bin/m4w-batch`) – CLI-Steuerung (inkl. automatischem `smt/control = off` auf Kernel `6.12.x`)
- `/opt/Mod4Win-Worker/orig_bin/` – Originale 16-Bit `MOD4WIN.EXE`, `MOD4WIN_IDO0..3.EXE`, `PLAYER32.DLL`, `MOD4WIN.INI`
- `/mnt/scratch/` – Lokale 256-GB-NVMe (XFS, `125M` Inodes) für verlustfreie High-IOPS-Zwischenergebnisse bei Hunderttausenden Report-Dateien
- `/mnt/mods/` – Read-Only NFSv4-Mount von `argus.berilia.net:/volume1/MediaAudio/MOD_MID_SID/MOD`
- `/mnt/nas/mod4win-regression/` – Persistente Korpus- (`corpus/Modland`) und Ergebnisablage (`results/<lauf>/`) auf `Argus`

## Bedienung

### 1. Worker von Daystrom aus installieren oder aktualisieren

```powershell
# Auf Bare-Metal ExocompA2 (Standard, zuerst per Shelly http://192.168.11.27 einschalten):
pwsh -NoProfile -File /mnt/targets/Data/Mod4Win/deploy/exocomp/Install-ExocompWorker.ps1 -BuildBinary
```

### 2. Batch-Lauf starten (direkt lokal oder per SSH auf ExocompA2)

Synchron mit Live-Ausgabe (setzt auf Kernel `6.12.x` automatisch `smt/control=off`, wählt `48` Worker und `88 %` Host-RAM-Limit):

```powershell
ssh root@192.168.10.29 "m4w-batch /mnt/mods/MOD -ResultPath /mnt/scratch/results/mod_smoke"
```

Als abgekoppelter Hintergrund-Job (`-Detach`) für Großkorpora (z. B. Modland auf lokalem NVMe-Scratch):

```powershell
ssh root@192.168.10.29 "m4w-batch /mnt/nas/mod4win-regression/corpus/Modland -ResultPath /mnt/scratch/results/modland_run -Detach"
```

> **Hinweis zu Dateinamen:** Sowohl PC-Endungen (`.mod`, `.nst`, `.xm`, `.s3m`, `.mtm`, `.669`, `.ult`, `.far`, `.stm`, `.okt`, `.okta`, `.wow`, `.it`, `.umx`) als auch Amiga-/Modland-Präfixnamen (`mod.<titel>`, `okt.<titel>`, …) werden automatisch erkannt. Bereits geprüfte Module in `pass/`, `fail/` oder `timeout/` werden über `_corpus_files.cache` + `O(1)`-RAM-Pre-Skip in Sekundenbruchteilen übersprungen (`SKIP`), sofern nicht `-RetryFails` oder `-RetryTimeouts` angegeben wird.

### 3. Status prüfen / Logs verfolgen / Stoppen

```powershell
# Zählerstand (PASS / FAIL / TIMEOUT) + letzte Logzeilen anzeigen
ssh root@192.168.10.29 "m4w-batch -Status -CheckResultPath /mnt/scratch/results/modland_run"

# Live-Stream eines laufenden Hintergrund-Batches
ssh root@192.168.10.29 "podman logs -f m4w-reg-batch"

# Geordneten Abbruch auslösen (bereits geschriebene Ergebnisse bleiben erhalten)
ssh root@192.168.10.29 "m4w-batch -Stop"
```
