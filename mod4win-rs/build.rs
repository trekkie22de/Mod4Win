use std::env;
use std::fs;
use std::path::PathBuf;

const HELP_LANGS: &[&str] = &["de", "en", "fr", "es", "it", "nl", "grk"];

struct BitWriter {
    out: Vec<u8>,
    bit_buf: u32,
    bit_cnt: u8,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, val: u32, nbits: u8) {
        self.bit_buf |= (val & ((1u32 << nbits) - 1)) << self.bit_cnt;
        self.bit_cnt += nbits;
        while self.bit_cnt >= 8 {
            self.out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
        }
    }

    #[inline]
    fn write_huff(&mut self, code: u16, nbits: u8) {
        let mut rev = 0u32;
        for i in 0..nbits {
            if (code & (1 << (nbits - 1 - i))) != 0 {
                rev |= 1 << i;
            }
        }
        self.write_bits(rev, nbits);
    }

    fn write_fixed_sym(&mut self, sym: u16) {
        match sym {
            0..=143 => self.write_huff(0x30 + sym, 8),
            144..=255 => self.write_huff(0x190 + (sym - 144), 9),
            256..=279 => self.write_huff(sym - 256, 7),
            280..=287 => self.write_huff(0xC0 + (sym - 280), 8),
            _ => unreachable!(),
        }
    }

    fn write_fixed_len(&mut self, len: usize) {
        const BASE: [usize; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        const EXTRA: [u8; 29] = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
        ];
        let mut idx = 0;
        for i in (0..29).rev() {
            if len >= BASE[i] {
                idx = i;
                break;
            }
        }
        self.write_fixed_sym(257 + idx as u16);
        let eb = EXTRA[idx];
        if eb > 0 {
            self.write_bits((len - BASE[idx]) as u32, eb);
        }
    }

    fn write_fixed_dist(&mut self, dist: usize) {
        const BASE: [usize; 30] = [
            1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
            1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
        ];
        const EXTRA: [u8; 30] = [
            0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
            12, 13, 13,
        ];
        let mut idx = 0;
        for i in (0..30).rev() {
            if dist >= BASE[i] {
                idx = i;
                break;
            }
        }
        self.write_huff(idx as u16, 5);
        let eb = EXTRA[idx];
        if eb > 0 {
            self.write_bits((dist - BASE[idx]) as u32, eb);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_cnt > 0 {
            self.out.push((self.bit_buf & 0xFF) as u8);
        }
        self.out
    }
}

/// Compress `data` into a raw RFC-1951 Deflate stream using Fixed Huffman codes + LZ77 hash chains.
fn deflate_compress_fixed(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new(data.len() / 2 + 128);
    // 4-byte little-endian uncompressed length header expected by WinHelpBook::decompress_embedded_help_html
    bw.out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    // Single final block (BFINAL=1) with Fixed Huffman (BTYPE=01)
    bw.write_bits(1, 1);
    bw.write_bits(1, 2);

    const HASH_BITS: usize = 15;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = vec![usize::MAX; HASH_SIZE];
    let mut prev = vec![usize::MAX; data.len()];

    let hash3 = |p: usize| -> usize {
        (((data[p] as usize) << 10) ^ ((data[p + 1] as usize) << 5) ^ (data[p + 2] as usize))
            & (HASH_SIZE - 1)
    };

    let mut pos = 0;
    while pos < data.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if pos + 3 <= data.len() {
            let h = hash3(pos);
            let mut cur = head[h];
            prev[pos] = cur;
            head[h] = pos;

            let max_len = (data.len() - pos).min(258);
            let mut chain_steps = 0;
            while cur != usize::MAX && pos - cur <= 32768 && chain_steps < 96 {
                chain_steps += 1;
                if data[cur + best_len] == data[pos + best_len] {
                    let mut l = 0;
                    while l < max_len && data[cur + l] == data[pos + l] {
                        l += 1;
                    }
                    if l >= 3 && l > best_len {
                        best_len = l;
                        best_dist = pos - cur;
                        if l == max_len {
                            break;
                        }
                    }
                }
                cur = prev[cur];
            }
        }

        if best_len >= 3 {
            bw.write_fixed_len(best_len);
            bw.write_fixed_dist(best_dist);
            for step in 1..best_len {
                let p = pos + step;
                if p + 3 <= data.len() {
                    let h = hash3(p);
                    prev[p] = head[h];
                    head[h] = p;
                }
            }
            pos += best_len;
        } else {
            bw.write_fixed_sym(data[pos] as u16);
            pos += 1;
        }
    }

    // End of block (256)
    bw.write_fixed_sym(256);
    bw.finish()
}

fn push_res_record(
    out: &mut Vec<u8>,
    type_ordinal: u16,
    name_ordinal: u16,
    memory_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    let data_size = data.len() as u32;
    let header_size = 32u32;
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    // Type ordinal: 0xFFFF followed by u16 ordinal
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_ordinal.to_le_bytes());
    // Name ordinal: 0xFFFF followed by u16 ordinal
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_ordinal.to_le_bytes());
    // DataVersion (u32), MemoryFlags (u16), LanguageId (u16), Version (u32), Characteristics (u32)
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&lang_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // Resource payload padded to 4-byte DWORD alignment
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// Derives the classic 4-character MOD4WIN retro display version (`"3.20"`, `"3.12"`, `"3.30 Beta 1"`)
/// deterministically from Cargo's SemVer (`MAJOR.MINOR.PATCH[-PRE]`).
fn compute_display_version(major: u16, minor: u16, patch: u16, pre: &str) -> String {
    let base = if patch < 10 {
        format!("{major}.{minor}{patch}")
    } else {
        format!("{major}.{minor}0.{patch}")
    };
    if pre.trim().is_empty() {
        return base;
    }
    let norm_pre = pre.trim();
    let pretty_pre = if let Some(rest) = norm_pre.strip_prefix("beta.") {
        format!("Beta {rest}")
    } else if norm_pre.eq_ignore_ascii_case("beta") {
        "Beta".to_string()
    } else if let Some(rest) = norm_pre.strip_prefix("rc.") {
        format!("RC {rest}")
    } else {
        norm_pre.to_string()
    };
    format!("{base} {pretty_pre}")
}

/// Replaces `{{VERSION}}` placeholders and normalizes `"MOD4WIN X.YY"` document/banner headers
/// in `help_*.html` during compression without altering historical `"Version X.YY"` changelog lines.
fn inject_help_version(raw_html: &[u8], display_ver: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(raw_html) else {
        return raw_html.to_vec();
    };
    let target_app = format!("MOD4WIN {display_ver}");
    let expanded = text.replace("{{VERSION}}", display_ver);

    // Also normalize any `"MOD4WIN 3.XX[.PP][ Beta N| RC N]"` occurrences to `target_app`
    // while leaving `"MOD4WIN 2.xx"` historical references untouched!
    let bytes = expanded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + 64);
    let mut i = 0;
    while i < bytes.len() {
        if i + 12 <= bytes.len()
            && &bytes[i..i + 8] == b"MOD4WIN "
            && bytes[i + 8].is_ascii_digit()
            && bytes[i + 8] >= b'3'
            && bytes[i + 9] == b'.'
            && bytes[i + 10].is_ascii_digit()
            && bytes[i + 11].is_ascii_digit()
        {
            out.extend_from_slice(target_app.as_bytes());
            i += 12;
            // Consume optional `.PATCH` suffix (e.g. `.10`)
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            // Consume optional ` Beta[ N]` / ` RC[ N]` pre-release suffix
            let rem = &expanded[i..];
            for kw in [" Beta", " RC"] {
                if let Some(after_kw) = rem.strip_prefix(kw) {
                    i += kw.len();
                    if let Some(after_sp) = after_kw.strip_prefix(' ') {
                        let digits = after_sp
                            .bytes()
                            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.')
                            .count();
                        if digits > 0 {
                            i += 1 + digits;
                        }
                    }
                    break;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
}

fn align4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn build_ver_string_entry(key: &str, val: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    let val_words = (val.encode_utf16().count() + 1) as u16;
    b.extend_from_slice(&val_words.to_le_bytes()); // wValueLength (in WCHARs)
    b.extend_from_slice(&1u16.to_le_bytes()); // wType = 1 (text)
    push_utf16_nul(&mut b, key);
    align4(&mut b);
    push_utf16_nul(&mut b, val);
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

/// Builds a standard Win32 `VS_VERSION_INFO` (`RT_VERSION = 16`, ID `1`) binary resource.
fn build_vs_version_info(major: u16, minor: u16, patch: u16, display_ver: &str, semver: &str) -> Vec<u8> {
    let mut root = Vec::with_capacity(512);
    root.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    root.extend_from_slice(&52u16.to_le_bytes()); // wValueLength = sizeof(VS_FIXEDFILEINFO) = 52
    root.extend_from_slice(&0u16.to_le_bytes()); // wType = 0 (binary)
    push_utf16_nul(&mut root, "VS_VERSION_INFO");
    align4(&mut root);

    // VS_FIXEDFILEINFO (52 bytes)
    let file_ver_ms: u32 = ((major as u32) << 16) | (minor as u32);
    let file_ver_ls: u32 = (patch as u32) << 16;
    root.extend_from_slice(&0xFEEF_04BDu32.to_le_bytes()); // dwSignature
    root.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwStrucVersion (1.0)
    root.extend_from_slice(&file_ver_ms.to_le_bytes()); // dwFileVersionMS
    root.extend_from_slice(&file_ver_ls.to_le_bytes()); // dwFileVersionLS
    root.extend_from_slice(&file_ver_ms.to_le_bytes()); // dwProductVersionMS
    root.extend_from_slice(&file_ver_ls.to_le_bytes()); // dwProductVersionLS
    root.extend_from_slice(&0x0000_003Fu32.to_le_bytes()); // dwFileFlagsMask
    root.extend_from_slice(&0u32.to_le_bytes()); // dwFileFlags
    root.extend_from_slice(&0x0004_0004u32.to_le_bytes()); // dwFileOS = VOS_NT_WINDOWS32
    root.extend_from_slice(&0x0000_0001u32.to_le_bytes()); // dwFileType = VFT_APP
    root.extend_from_slice(&0u32.to_le_bytes()); // dwFileSubtype
    root.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateMS
    root.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateLS
    align4(&mut root);

    // StringTable "040904B0" (US English, Unicode)
    let mut str_table = Vec::with_capacity(320);
    str_table.extend_from_slice(&0u16.to_le_bytes()); // wLength
    str_table.extend_from_slice(&0u16.to_le_bytes()); // wValueLength = 0
    str_table.extend_from_slice(&1u16.to_le_bytes()); // wType = 1
    push_utf16_nul(&mut str_table, "040904B0");
    align4(&mut str_table);

    let prod_ver_str = format!("MOD4WIN {display_ver} (v{semver})");
    let entries = [
        ("CompanyName", "Kay Bruns / MOD4WIN Open-Source Port"),
        ("FileDescription", "MOD4WIN Bit-Exact Tracker Player"),
        ("FileVersion", semver),
        ("InternalName", "mod4win-rs"),
        ("LegalCopyright", "Original (c) 1994-1996 Kay Bruns; Rust Port 2026"),
        ("OriginalFilename", "mod4win.exe"),
        ("ProductName", "MOD4WIN"),
        ("ProductVersion", prod_ver_str.as_str()),
    ];
    for (k, v) in entries {
        align4(&mut str_table);
        str_table.extend_from_slice(&build_ver_string_entry(k, v));
    }
    let st_len = str_table.len() as u16;
    str_table[0..2].copy_from_slice(&st_len.to_le_bytes());

    // StringFileInfo wrapper
    let mut sfi = Vec::with_capacity(str_table.len() + 40);
    sfi.extend_from_slice(&0u16.to_le_bytes());
    sfi.extend_from_slice(&0u16.to_le_bytes());
    sfi.extend_from_slice(&1u16.to_le_bytes());
    push_utf16_nul(&mut sfi, "StringFileInfo");
    align4(&mut sfi);
    sfi.extend_from_slice(&str_table);
    let sfi_len = sfi.len() as u16;
    sfi[0..2].copy_from_slice(&sfi_len.to_le_bytes());

    root.extend_from_slice(&sfi);
    align4(&mut root);

    // VarFileInfo + Translation (0x0409, 1200)
    let mut var_entry = Vec::with_capacity(36);
    var_entry.extend_from_slice(&0u16.to_le_bytes());
    var_entry.extend_from_slice(&4u16.to_le_bytes()); // 4 bytes
    var_entry.extend_from_slice(&0u16.to_le_bytes()); // binary
    push_utf16_nul(&mut var_entry, "Translation");
    align4(&mut var_entry);
    var_entry.extend_from_slice(&0x0409u16.to_le_bytes());
    var_entry.extend_from_slice(&1200u16.to_le_bytes());
    let ve_len = var_entry.len() as u16;
    var_entry[0..2].copy_from_slice(&ve_len.to_le_bytes());

    let mut vfi = Vec::with_capacity(64);
    vfi.extend_from_slice(&0u16.to_le_bytes());
    vfi.extend_from_slice(&0u16.to_le_bytes());
    vfi.extend_from_slice(&1u16.to_le_bytes());
    push_utf16_nul(&mut vfi, "VarFileInfo");
    align4(&mut vfi);
    vfi.extend_from_slice(&var_entry);
    let vfi_len = vfi.len() as u16;
    vfi[0..2].copy_from_slice(&vfi_len.to_le_bytes());

    root.extend_from_slice(&vfi);
    let root_len = root.len() as u16;
    root[0..2].copy_from_slice(&root_len.to_le_bytes());
    root
}

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=assets/MOD4WIN.ico");
    println!("cargo:rerun-if-changed=help");

    let semver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "3.2.0".to_string());
    let major: u16 = env::var("CARGO_PKG_VERSION_MAJOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let minor: u16 = env::var("CARGO_PKG_VERSION_MINOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2);
    let patch: u16 = env::var("CARGO_PKG_VERSION_PATCH")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let pre = env::var("CARGO_PKG_VERSION_PRE").unwrap_or_default();

    let display_ver = compute_display_version(major, minor, patch, &pre);
    println!("cargo:rustc-env=MOD4WIN_DISPLAY_VER={display_ver}");
    println!("cargo:rustc-env=MOD4WIN_APP_TITLE=MOD4WIN {display_ver}");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // 1. Read & compress all 7 language help HTML files into OUT_DIR/help_*.deflate
    //    (Read-only selection of whichever copy is newer — never mutate source tree during build!)
    let crate_help_dir = manifest_dir.join("help");
    let root_help_dir = manifest_dir.parent().map(|p| p.join("help"));

    for lang in HELP_LANGS {
        let filename = format!("help_{}.html", lang);
        let crate_path = crate_help_dir.join(&filename);
        println!("cargo:rerun-if-changed={}", crate_path.display());

        let mut src_path = crate_path.clone();
        if let Some(ref rdir) = root_help_dir {
            let root_path = rdir.join(&filename);
            println!("cargo:rerun-if-changed={}", root_path.display());
            match (fs::metadata(&crate_path), fs::metadata(&root_path)) {
                (Ok(m_crate), Ok(m_root)) => {
                    if let (Ok(t_crate), Ok(t_root)) = (m_crate.modified(), m_root.modified())
                        && t_root > t_crate
                    {
                        src_path = root_path;
                    }
                }
                (Err(_), Ok(_)) => {
                    src_path = root_path;
                }
                _ => {}
            }
        }

        let raw_html = fs::read(&src_path)
            .unwrap_or_else(|e| panic!("Failed to read {}: {}", src_path.display(), e));
        let html_bytes = inject_help_version(&raw_html, &display_ver);
        let compressed = deflate_compress_fixed(&html_bytes);
        let out_path = out_dir.join(format!("help_{}.deflate", lang));
        fs::write(&out_path, &compressed)
            .unwrap_or_else(|e| panic!("Failed to write {}: {}", out_path.display(), e));
    }

    // 2. Windows-only: stack size & MOD4WIN.ico application icon resource
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    // Auf 32-Bit x86 (insb. Windows 3.11 + Win32s 1.30c auf 80486 mit 8-16 MB RAM!) reservieren wir
    // schlanke 2 MB Stack (64 KB initial commit), während 64-Bit-Builds weiterhin 16 MB erhalten.
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        if target_arch == "x86" {
            println!("cargo:rustc-link-arg=/STACK:2097152,65536");
        } else {
            println!("cargo:rustc-link-arg=/STACK:16777216");
        }
    } else if target_env == "gnu" {
        if target_arch == "x86" {
            println!("cargo:rustc-link-arg=-Wl,--stack,2097152");
        } else {
            println!("cargo:rustc-link-arg=-Wl,--stack,16777216");
        }
    }

    let ico_path = manifest_dir.join("assets").join("MOD4WIN.ico");
    let Ok(ico_bytes) = fs::read(&ico_path) else {
        return;
    };
    if ico_bytes.len() < 22 {
        return;
    }

    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]) as usize;
    if count == 0 || ico_bytes.len() < 6 + count * 16 {
        return;
    }

    let mut res = Vec::with_capacity(1024);
    // 1. 32-byte empty resource file header marker
    push_res_record(&mut res, 0, 0, 0, 0, &[]);

    // 2. RT_ICON (Type 3) records + build RT_GROUP_ICON (Type 14) directory
    let mut grp_data = Vec::with_capacity(6 + count * 14);
    grp_data.extend_from_slice(&0u16.to_le_bytes()); // idReserved = 0
    grp_data.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICON)
    grp_data.extend_from_slice(&0u16.to_le_bytes()); // Platzhalter für valid_count

    let mut valid_count: u16 = 0;
    for idx in 0..count {
        let entry_off = 6 + idx * 16;
        let width = ico_bytes[entry_off];
        let height = ico_bytes[entry_off + 1];
        let color_count = ico_bytes[entry_off + 2];
        let dir_planes = u16::from_le_bytes([ico_bytes[entry_off + 4], ico_bytes[entry_off + 5]]);
        let dir_bpp = u16::from_le_bytes([ico_bytes[entry_off + 6], ico_bytes[entry_off + 7]]);
        let bytes_in_res = u32::from_le_bytes([
            ico_bytes[entry_off + 8],
            ico_bytes[entry_off + 9],
            ico_bytes[entry_off + 10],
            ico_bytes[entry_off + 11],
        ]) as usize;
        let img_off = u32::from_le_bytes([
            ico_bytes[entry_off + 12],
            ico_bytes[entry_off + 13],
            ico_bytes[entry_off + 14],
            ico_bytes[entry_off + 15],
        ]) as usize;

        if img_off.saturating_add(bytes_in_res) > ico_bytes.len() || bytes_in_res < 40 {
            continue;
        }
        let img_slice = &ico_bytes[img_off..img_off + bytes_in_res];
        let is_png = img_slice.starts_with(b"\x89PNG\r\n\x1a\n");
        let (planes, bit_count) = if is_png {
            (
                dir_planes.max(1),
                if dir_bpp > 0 { dir_bpp } else { 32 },
            )
        } else {
            (
                u16::from_le_bytes([img_slice[12], img_slice[13]]).max(1),
                u16::from_le_bytes([img_slice[14], img_slice[15]]).max(4),
            )
        };
        valid_count = valid_count.saturating_add(1);
        let icon_id = valid_count;

        // RT_ICON = 3
        push_res_record(&mut res, 3, icon_id, 0x1010, 0x0409, img_slice);

        // GRPICONDIRENTRY (14 bytes)
        grp_data.push(width);
        grp_data.push(height);
        grp_data.push(color_count);
        grp_data.push(0); // bReserved = 0
        grp_data.extend_from_slice(&planes.to_le_bytes());
        grp_data.extend_from_slice(&bit_count.to_le_bytes());
        grp_data.extend_from_slice(&(bytes_in_res as u32).to_le_bytes());
        grp_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    if valid_count == 0 {
        return;
    }
    grp_data[4..6].copy_from_slice(&valid_count.to_le_bytes());

    // 3. RT_GROUP_ICON = 14, Name Ordinal = 1 (Main EXE icon)
    push_res_record(&mut res, 14, 1, 0x1030, 0x0409, &grp_data);

    // 4. RT_VERSION = 16, Name Ordinal = 1 (Win32 VS_VERSION_INFO derived from Cargo.toml)
    let ver_info = build_vs_version_info(major, minor, patch, &display_ver, &semver);
    push_res_record(&mut res, 16, 1, 0x0030, 0x0409, &ver_info);

    let res_path = out_dir.join("mod4win_icon.res");
    if fs::write(&res_path, &res).is_ok() {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
}
