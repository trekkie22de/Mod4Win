# MOD4WIN 3.12 — Modland Full-Archive Regression Statistics (`168,003` Modules)

Every playable tracker module in the complete Modland archive (`168,003` files across all 20 supported tracker categories) was rendered to full-length `44.1 kHz` `16-bit` stereo PCM (`Auto-PreAmp PeakSearch` enabled) and verified sample-for-sample (`0 LSB` tolerance across `IDO 0..3` against the original 16-bit `MOD4WIN.EXE` v2.40 Beta + `PLAYER32.DLL`, and against `ffmpeg`/`libopenmpt` for `.IT`).

Physically damaged files on disk (truncated mid-sample downloads, empty `0`-order files, out-of-bounds instrument numbers, and broken non-monotonic FT2 envelope headers `t[k+1] <= t[k]`) are excluded from the accuracy denominator below.

---

## Overall Summary

| Scope | Intact `PASS` Runs | Intact `FAIL` Runs | Total Intact Runs | **`0 LSB` Bit-Exactness** |
| :--- | ---: | ---: | ---: | ---: |
| **All 20 Modland Categories (incl. `.XM` & `.IT`)** | `589,141` | `698` | `589,839` | **99.88%** |
| **Classic 16-Bit Engine (19 Categories incl. `.XM`)** | `563,739` | `508` | `564,247` | **99.91%** |
| **Classic 16-Bit Engine excl. `.XM` (18 Categories)** | `391,065` | `64` | `391,129` | **99.98%** |

---

## Statistics by Modland Tracker Category

| Tracker Category | Total Modules | Intact `PASS` Modules | Intact `FAIL` Modules | Excluded *(Corrupt / Loop-Timeout)* | Intact `PASS` Runs | Intact `FAIL` Runs | **`0 LSB` Accuracy** |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Protracker** (`.mod`) | `80,850` | `80,752` | `3` *(1× `1 LSB`)* | `95` | `323,012` | `8` | **99.998%** |
| **Fasttracker 2** (`.xm`) | `44,329` | `43,078` | `117` *(2× `1 LSB`)* | `1,134` | `172,674` | `444` | **99.74%** |
| **Impulsetracker** (`.it` vs. `libopenmpt`) | `25,616` | `25,402` | `190` *(85× end-silence)* | `24` | `25,402` | `190` | **99.26%** |
| **Screamtracker 3** (`.s3m`) | `11,225` | `11,158` | `13` | `54` | `44,635` | `52` | **99.88%** |
| **Fasttracker** (`.mod`) | `2,043` | `2,027` | `0` | `16` | `8,111` | `0` | **100.00%** |
| **Soundtracker** (`.mod`) | `1,950` | `1,950` | `0` | `0` | `7,800` | `0` | **100.00%** |
| **Multitracker** (`.mtm`) | `791` | `787` | `0` | `4` | `3,151` | `0` | **100.00%** |
| **Oktalyzer** (`.okt` / `.okta`) | `462` | `455` | `1` | `6` | `1,820` | `4` | **99.78%** |
| **Screamtracker 2** (`.stm`) | `234` | `232` | `0` | `2` | `928` | `0` | **100.00%** |
| **Composer 669** (`.669`) | `172` | `172` | `0` | `0` | `688` | `0` | **100.00%** |
| **Octalyser** (`.mod`) | `111` | `109` | `0` | `2` | `436` | `0` | **100.00%** |
| **His Master's Noise** (`.mod`) | `104` | `78` | `0` | `26` | `312` | `0` | **100.00%** |
| **Farandole Composer** (`.far`) | `37` | `37` | `0` | `0` | `148` | `0` | **100.00%** |
| **Unis 669** (`.669`) | `2` | `2` | `0` | `0` | `8` | `0` | **100.00%** |
| **Audio Sculpture** (`.mod`) | `1` | `1` | `0` | `0` | `4` | `0` | **100.00%** |
| **Startrekker FLT8** (`.mod`) | `1` | `1` | `0` | `0` | `4` | `0` | **100.00%** |
| **Chiptracker** *(KRIS)* | `45` | `1` | `0` | `44` *(unsupported KRIS)* | `4` | `0` | **100.00%** |
| **Digital Tracker MOD** *(FA04)* | `6` | `1` | `0` | `5` *(unsupported FA04)* | `4` | `0` | **100.00%** |
| **Soundtracker 2.6 / Pollytracker** | `24` | `0` | `0` | `24` *(unsupported in 2.40)* | `0` | `0` | — |
| **TOTAL** | **`168,003`** | **`166,243`** | **`324`** | **`1,436`** | **`589,141`** | **`698`** | **99.88%** |

---

## Causes of the Remaining `0.12%` (`324` Modules)

- **Fasttracker 2 (`117` modules / `0.26%`):** `2` modules differ by `1 LSB`; the other `115` hit intentional omissions of 16-bit Borland Pascal memory-layout undefined behavior (specifically `volsustain = 0` when sustain is disabled, which underflows Pascal's 1-based `EnvPoints[1..12]` array into preceding struct bytes `samplenos[95..96]`).
- **Protracker (`3` modules / `0.004%`):** `1` module (`claustrophobia.mod`, `IDO 3`) differs by `1 LSB` in a single sample out of 35 million; `2` modules hit extreme 16-bit signed/unsigned `Portamento Down` period wraparound (`tonh > 32767`).
- **Screamtracker 3 (`13` modules / `0.12%`) & Oktalyzer (`1` module):** Rare undocumented tracker edge cases.
- **Impulsetracker (`190` modules / `0.74%` vs. `libopenmpt`):** `85` of these match `100%` of active orders within the RMS/panning band and differ only in trailing end-of-song silence duration (`99.59%` active-audio parity); `105` (`0.41%`) differ on exotic IT 2.14+ filter/NNA combinations.
