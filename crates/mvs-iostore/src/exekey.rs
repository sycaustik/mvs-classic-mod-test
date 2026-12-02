//! Player-local AES-256 key recovery from the player's own UE4/UE5 `*-Win64-Shipping.exe`, cryptographically verified
//! against an encrypted `.utoc` directory index. No keys are ever stored, committed, or printed by this module.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use aes::Aes256;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine;
use rayon::prelude::*;

use crate::crypto::AesKey;
use crate::toc::verify_directory_index;
use crate::{IoStoreError, Result};

const SHIPPING_EXE: &str = "MultiVersus-Win64-Shipping.exe";

/// Result of scanning a local game executable for a `.utoc` AES-256 key.
#[derive(Clone, Debug)]
pub struct ExeKeyScanReport {
    pub exe_path: PathBuf,
    pub key: Option<AesKey>,
    pub strategy: Option<&'static str>,
    pub candidates_tested: usize,
    pub elapsed_ms: u64,
}

/// Locates the shipping executable beside a UE5 `Content/Paks` directory.
pub fn find_shipping_exe_near(paks_dir: &Path) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    for anc in paks_dir.ancestors().take(4) {
        dirs.push(anc.join("Binaries/Win64"));
        dirs.push(anc.join("MultiVersus/Binaries/Win64"));
    }
    for dir in dirs {
        let exact = dir.join(SHIPPING_EXE);
        if exact.is_file() {
            return Some(exact);
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with("-win64-shipping.exe"))
            {
                return Some(p);
            }
        }
    }
    None
}

/// Cryptographic verifier backed by the encrypted `FIoDirectoryIndexResource` of a locked `.utoc`.
pub struct DirIndexOracle<'a> {
    encrypted_dir_index: &'a [u8],
    first_block: [u8; 16],
}

impl<'a> DirIndexOracle<'a> {
    pub fn new(encrypted_dir_index: &'a [u8]) -> Result<Self> {
        if encrypted_dir_index.len() < 16 || !encrypted_dir_index.len().is_multiple_of(16) {
            return Err(IoStoreError::Crypto(format!(
                "encrypted directory index length {} is not a non-empty multiple of 16",
                encrypted_dir_index.len()
            )));
        }
        let first_block: [u8; 16] = encrypted_dir_index[..16].try_into().unwrap();
        Ok(Self { encrypted_dir_index, first_block })
    }

    /// Fast 1-block AES-256 ECB check against the leading `FString MountPoint` of the directory index.
    #[inline]
    pub fn quick_check(&self, key: &[u8; 32]) -> bool {
        let cipher = Aes256::new(key.into());
        let mut b = self.first_block;
        cipher.decrypt_block((&mut b).into());

        let len = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if !(2..=256).contains(&len) {
            return false;
        }
        let n = len as usize;
        let visible_end = (4 + n - 1).min(16);
        if !b[4..visible_end].iter().all(|&c| (0x20..=0x7E).contains(&c)) {
            return false;
        }
        if 4 + n <= 16 {
            if b[4 + n - 1] != 0 {
                return false;
            }
            if !b[4..4 + n - 1].iter().any(|&c| c == b'/' || c == b'.') {
                return false;
            }
        } else if !b[4..16].iter().any(|&c| c == b'/' || c == b'.') {
            return false;
        }
        true
    }

    /// Full AES-256 ECB decryption and structural validation of the entire `.utoc` directory index.
    pub fn verify(&self, key: &[u8; 32]) -> bool {
        if !self.quick_check(key) {
            return false;
        }
        let aes = AesKey(*key);
        let mut dec = self.encrypted_dir_index.to_vec();
        aes.decrypt_ecb(&mut dec).is_ok() && verify_directory_index(&dec)
    }
}

/// Scans `exe_path` locally for a 256-bit AES key that cryptographically decrypts `encrypted_dir_index`.
pub fn find_key_in_exe(exe_path: &Path, encrypted_dir_index: &[u8]) -> Result<ExeKeyScanReport> {
    let bytes = std::fs::read(exe_path).map_err(|e| IoStoreError::Io(exe_path.to_path_buf(), e))?;
    let mut rep = find_key_in_exe_bytes(&bytes, encrypted_dir_index)?;
    rep.exe_path = exe_path.to_path_buf();
    Ok(rep)
}

/// Scans an in-memory PE executable buffer for a 256-bit AES key verified against `encrypted_dir_index`.
pub fn find_key_in_exe_bytes(exe: &[u8], encrypted_dir_index: &[u8]) -> Result<ExeKeyScanReport> {
    let start = Instant::now();
    let oracle = DirIndexOracle::new(encrypted_dir_index)?;
    let secs = parse_pe_sections(exe)?;
    let tested = AtomicUsize::new(0);

    let finish = |key: Option<AesKey>, strategy: Option<&'static str>| ExeKeyScanReport {
        exe_path: PathBuf::new(),
        key,
        strategy,
        candidates_tested: tested.load(Ordering::Relaxed),
        elapsed_ms: start.elapsed().as_millis() as u64,
    };

    // 1. Open Beta PFG masked callback + rijndaelSetupEncrypt XOR mask.
    if let Some(k) = try_pfg_beta_masked(exe, &secs) {
        tested.fetch_add(1, Ordering::Relaxed);
        if oracle.verify(&k) {
            return Ok(finish(Some(AesKey(k)), Some("pfg-beta-masked")));
        }
    }

    // 2. Standard UE4/UE5 `.text` immediate DWORD stores (`mov dword [reg+off], imm32`), plus capture any 32-dword
    //    low-byte clusters for generalized PFG masked key recovery below.
    let pfg_low_clusters: Mutex<Vec<[u8; 32]>> = Mutex::new(Vec::new());
    if let Some(k) = scan_text_c7_dwords(exe, &secs, &oracle, &tested, &pfg_low_clusters) {
        return Ok(finish(Some(AesKey(k)), Some("text-c7-dwords")));
    }

    // 3. `.text` 64-bit immediate loads (`mov r64, imm64` x4).
    if let Some(k) = scan_text_mov_imm64(exe, &secs, &oracle, &tested) {
        return Ok(finish(Some(AesKey(k)), Some("text-mov-imm64")));
    }

    // 4. `.text` RIP-relative 16-byte XMM / 32-byte YMM loads (including non-contiguous halves & XMM XOR pairs).
    if let Some(k) = scan_text_xmm_rip(exe, &secs, &oracle, &tested) {
        return Ok(finish(Some(AesKey(k)), Some("text-xmm-rip")));
    }

    // 5. `.text` 32-bit register immediate loads (`mov r32, imm32` x8) and 32-byte immediate stores (`mov byte`).
    if let Some(k) = scan_text_imm32_and_bytes(exe, &secs, &oracle, &tested) {
        return Ok(finish(Some(AesKey(k)), Some("text-imm32-bytes")));
    }

    // 6. `.rdata`/`.data` Base64 (ASCII & UTF-16LE) and Hex (ASCII & UTF-16LE) key strings.
    if let Some(k) = scan_data_strings(exe, &secs, &oracle, &tested) {
        return Ok(finish(Some(AesKey(k)), Some("data-strings")));
    }

    // 7. Parallel scan of raw high-entropy 32-byte slices in non-executable data sections (4-byte aligned, then any).
    if let Some(k) = scan_data_raw(exe, &secs, &oracle, &tested, true) {
        return Ok(finish(Some(AesKey(k)), Some("data-raw-aligned")));
    }

    // 8. Generalized PFG masked key recovery (any 32-dword low-byte cluster XORed with any RIP-relative 128-byte mask).
    let low_clusters = pfg_low_clusters.into_inner().unwrap_or_default();
    if !low_clusters.is_empty()
        && let Some(k) = scan_pfg_generalized_masked(exe, &secs, &low_clusters, &oracle, &tested)
    {
        return Ok(finish(Some(AesKey(k)), Some("pfg-generalized-masked")));
    }

    // 9. Final unaligned raw data scan (high distinct-byte threshold).
    if let Some(k) = scan_data_raw(exe, &secs, &oracle, &tested, false) {
        return Ok(finish(Some(AesKey(k)), Some("data-raw-unaligned")));
    }

    Ok(finish(None, None))
}

// --- Minimal safe PE32+ section parser ---

#[derive(Clone, Debug)]
struct PeSection {
    rva: u32,
    vsize: u32,
    raw: u32,
    raw_size: u32,
    executable: bool,
}

impl PeSection {
    fn file_slice<'a>(&self, exe: &'a [u8]) -> &'a [u8] {
        let s = self.raw as usize;
        let e = s.saturating_add(self.raw_size as usize).min(exe.len());
        if s >= e { &[] } else { &exe[s..e] }
    }
}

fn u16_le(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_le(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn parse_pe_sections(exe: &[u8]) -> Result<Vec<PeSection>> {
    if u16_le(exe, 0) != Some(0x5A4D) {
        return Err(IoStoreError::Format("not a PE executable (missing MZ header)".into()));
    }
    let pe = u32_le(exe, 0x3C).ok_or_else(|| IoStoreError::Format("truncated DOS header".into()))? as usize;
    if u32_le(exe, pe) != Some(0x0000_4550) {
        return Err(IoStoreError::Format("not a PE executable (missing PE\\0\\0 signature)".into()));
    }
    let count = u16_le(exe, pe + 6).ok_or_else(|| IoStoreError::Format("truncated COFF header".into()))? as usize;
    let opt_size = u16_le(exe, pe + 20).ok_or_else(|| IoStoreError::Format("truncated COFF header".into()))? as usize;
    let mut o = pe + 24 + opt_size;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let vsize = u32_le(exe, o + 8).ok_or_else(|| IoStoreError::Format("truncated PE section table".into()))?;
        let rva = u32_le(exe, o + 12).ok_or_else(|| IoStoreError::Format("truncated PE section table".into()))?;
        let raw_size = u32_le(exe, o + 16).ok_or_else(|| IoStoreError::Format("truncated PE section table".into()))?;
        let raw = u32_le(exe, o + 20).ok_or_else(|| IoStoreError::Format("truncated PE section table".into()))?;
        let chars = u32_le(exe, o + 36).ok_or_else(|| IoStoreError::Format("truncated PE section table".into()))?;
        out.push(PeSection { rva, vsize, raw, raw_size, executable: (chars & 0x2000_0000) != 0 });
        o += 40;
    }
    Ok(out)
}

fn off_to_rva(secs: &[PeSection], off: u64) -> Option<u64> {
    let s = secs.iter().find(|x| off >= u64::from(x.raw) && off < u64::from(x.raw) + u64::from(x.raw_size))?;
    Some(off - u64::from(s.raw) + u64::from(s.rva))
}

fn rva_to_off(secs: &[PeSection], rva: u64, len: u64) -> Option<usize> {
    let s = secs
        .iter()
        .find(|x| rva >= u64::from(x.rva) && rva + len <= u64::from(x.rva) + u64::from(x.vsize.min(x.raw_size)))?;
    Some((rva - u64::from(s.rva) + u64::from(s.raw)) as usize)
}

#[inline]
fn distinct_bytes(k: &[u8; 32]) -> u32 {
    let mut bits = [0u64; 4];
    for &b in k {
        bits[(b >> 6) as usize] |= 1u64 << (b & 63);
    }
    bits[0].count_ones() + bits[1].count_ones() + bits[2].count_ones() + bits[3].count_ones()
}

#[inline]
fn check_candidate(key: &[u8; 32], min_distinct: u32, oracle: &DirIndexOracle<'_>, tested: &AtomicUsize) -> bool {
    if distinct_bytes(key) < min_distinct {
        return false;
    }
    tested.fetch_add(1, Ordering::Relaxed);
    oracle.verify(key)
}

// --- Strategy 1: Open Beta PFG masked callback ---

fn find_sig_once(b: &[u8], pat: &[Option<u8>]) -> Option<usize> {
    let first = pat[0]?;
    let mut hit = None;
    let mut i = 0;
    while let Some(k) = b[i..].iter().position(|&c| c == first) {
        let at = i + k;
        i = at + 1;
        if at + pat.len() > b.len() {
            break;
        }
        if pat.iter().zip(&b[at..]).all(|(w, &c)| w.is_none_or(|w| w == c)) {
            if hit.is_some() {
                return None;
            }
            hit = Some(at);
        }
    }
    hit
}

fn try_pfg_beta_masked(exe: &[u8], secs: &[PeSection]) -> Option<[u8; 32]> {
    const CALLBACK: &[Option<u8>] = &[
        Some(0x40),
        Some(0x55),
        Some(0x48),
        Some(0x8D),
        Some(0x6C),
        Some(0x24),
        Some(0xA9),
        Some(0x48),
        Some(0x81),
        Some(0xEC),
        None,
        None,
        None,
        None,
        Some(0x48),
        Some(0x8B),
        Some(0x05),
        None,
        None,
        None,
        None,
        Some(0x48),
        Some(0x33),
        Some(0xC4),
        Some(0x48),
        Some(0x89),
        Some(0x45),
        Some(0x47),
        Some(0x48),
        Some(0x8D),
        Some(0x55),
        Some(0x46),
    ];
    const KEY_SETUP: &[Option<u8>] = &[
        Some(0x40),
        Some(0x53),
        Some(0x55),
        Some(0x56),
        Some(0x57),
        Some(0x41),
        Some(0x57),
        Some(0x44),
        Some(0x0F),
        Some(0xB6),
        Some(0x1A),
        Some(0x4C),
        Some(0x8B),
        Some(0xCA),
        Some(0x0F),
        Some(0xBE),
        Some(0x05),
        None,
        None,
        None,
        None,
        Some(0x4C),
        Some(0x8B),
        Some(0xF9),
        Some(0x44),
        Some(0x33),
        Some(0xD8),
    ];

    let mut p = find_sig_once(exe, CALLBACK)? + CALLBACK.len();
    let mut stores: Vec<(i8, u8)> = Vec::with_capacity(32);
    loop {
        if p + 7 <= exe.len() && exe[p] == 0xC7 && exe[p + 1] == 0x45 {
            stores.push((exe[p + 2] as i8, exe[p + 3]));
            p += 7;
        } else if p + 4 <= exe.len() && exe[p..p + 4] == [0x48, 0x8D, 0x41, 0x7F] {
            p += 4;
        } else if p + 3 <= exe.len() && exe[p..p + 3] == [0x48, 0x3B, 0xCA] {
            break;
        } else {
            return None;
        }
    }
    if stores.len() != 32 {
        return None;
    }
    stores.sort_by_key(|s| s.0);
    for (i, s) in stores.iter().enumerate() {
        if i32::from(s.0) != i32::from(stores[0].0) + 4 * i as i32 {
            return None;
        }
    }

    let at = find_sig_once(exe, KEY_SETUP)? + 14;
    let disp = i64::from(u32_le(exe, at + 3)? as i32);
    let target = (off_to_rva(secs, at as u64)? as i64 + 7 + disp) as u64;
    let off = rva_to_off(secs, target, 128)?;
    let mask = exe.get(off..off + 128)?;

    let mut key = [0u8; 32];
    for (i, k) in key.iter_mut().enumerate() {
        *k = stores[i].1 ^ mask[4 * i];
    }
    Some(key)
}

// --- Strategy 2: `.text` `mov dword ptr [reg+disp], imm32` (C7) cluster scanner ---

/// Decodes a `mov dword ptr [base + disp], imm32` instruction at `b[pos..]` if present.
/// Returns `(instruction_len, base_reg_id, displacement, imm32)`.
#[inline]
fn decode_c7_dword_store(b: &[u8], pos: usize) -> Option<(usize, u8, i32, u32)> {
    let mut p = pos;
    let mut rex_b = 0u8;
    let first = *b.get(p)?;
    if (first & 0xF0) == 0x40 {
        if (first & 0x08) != 0 {
            return None; // REX.W means qword sign-extended store, not 32-bit key word
        }
        rex_b = (first & 1) << 3;
        p += 1;
    }
    if *b.get(p)? != 0xC7 {
        return None;
    }
    let modrm = *b.get(p + 1)?;
    let reg_field = (modrm >> 3) & 7;
    if reg_field != 0 {
        return None;
    }
    let mode = modrm >> 6;
    if mode == 3 {
        return None; // register-direct
    }
    let rm = modrm & 7;
    p += 2;

    let base_reg;
    if rm == 4 {
        // SIB byte (e.g. [rsp + disp] uses SIB = 0x24)
        let sib = *b.get(p)?;
        p += 1;
        let idx = (sib >> 3) & 7;
        if idx != 4 {
            return None; // indexed addressing, not simple [base + disp]
        }
        base_reg = (sib & 7) | rex_b;
        if mode == 0 && (sib & 7) == 5 {
            return None;
        }
    } else {
        if mode == 0 && rm == 5 {
            return None; // [rip + disp32]
        }
        base_reg = rm | rex_b;
    }

    let disp = match mode {
        0 => 0i32,
        1 => i32::from(*b.get(p)? as i8),
        2 => u32_le(b, p)? as i32,
        _ => return None,
    };
    p += match mode {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    let imm = u32_le(b, p)?;
    p += 4;
    Some((p - pos, base_reg, disp, imm))
}

fn scan_text_c7_dwords(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
    pfg_low_clusters: &Mutex<Vec<[u8; 32]>>,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 1 << 20;
    const OVERLAP: usize = 640;
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| s.executable) {
        let data = sec.file_slice(exe);
        if data.len() < 48 {
            continue;
        }
        let n_chunks = data.len().div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let win_end = (end + OVERLAP).min(data.len());
            let mut stores: Vec<(i32, u32)> = Vec::with_capacity(40);
            let mut i = start;
            while i < end {
                if found.load(Ordering::Relaxed) {
                    return None;
                }
                let b0 = data[i];
                if b0 != 0xC7 && (b0 & 0xF0) != 0x40 {
                    i += 1;
                    continue;
                }
                let Some((ilen, base_reg, d0, imm0)) = decode_c7_dword_store(data, i) else {
                    i += 1;
                    continue;
                };
                stores.clear();
                stores.push((d0, imm0));
                let scan_limit = (i + 512).min(win_end);
                let mut j = i + ilen;
                while j < scan_limit && stores.len() < 36 {
                    if let Some((jl, br, d, imm)) = decode_c7_dword_store(data, j)
                        && br == base_reg
                    {
                        if !stores.iter().any(|&(od, _)| od == d) {
                            stores.push((d, imm));
                        }
                        j += jl;
                        continue;
                    }
                    j += 1;
                }
                if stores.len() >= 8 {
                    stores.sort_by_key(|&(d, _)| d);
                    // Check every contiguous 8-dword (32-byte) run.
                    for w in stores.windows(8) {
                        let base = w[0].0;
                        if w.iter().enumerate().all(|(idx, &(d, _))| d == base + (idx as i32) * 4) {
                            let mut key = [0u8; 32];
                            for (idx, &(_, imm)) in w.iter().enumerate() {
                                key[idx * 4..idx * 4 + 4].copy_from_slice(&imm.to_le_bytes());
                            }
                            if check_candidate(&key, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(key);
                            }
                        }
                    }
                    // Also capture 32-contiguous-dword low-byte clusters (PFG masked callback pattern).
                    if stores.len() >= 32 {
                        for w in stores.windows(32) {
                            let base = w[0].0;
                            if w.iter().enumerate().all(|(idx, &(d, _))| d == base + (idx as i32) * 4) {
                                let mut low = [0u8; 32];
                                for (idx, &(_, imm)) in w.iter().enumerate() {
                                    low[idx] = (imm & 0xFF) as u8;
                                }
                                if check_candidate(&low, 8, oracle, tested) {
                                    found.store(true, Ordering::Relaxed);
                                    return Some(low);
                                }
                                if distinct_bytes(&low) >= 8
                                    && let Ok(mut guard) = pfg_low_clusters.lock()
                                    && guard.len() < 64
                                    && !guard.contains(&low)
                                {
                                    guard.push(low);
                                }
                            }
                        }
                    }
                    i = j.min(end);
                } else {
                    i += ilen;
                }
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

// --- Strategy 3: `.text` `mov r64, imm64` (48/49 B8..BF) x4 ---

#[inline]
fn decode_mov_imm64(b: &[u8], pos: usize) -> Option<(u8, u64)> {
    let rex = *b.get(pos)?;
    if rex != 0x48 && rex != 0x49 {
        return None;
    }
    let op = *b.get(pos + 1)?;
    if !(0xB8..=0xBF).contains(&op) {
        return None;
    }
    let bytes: [u8; 8] = b.get(pos + 2..pos + 10)?.try_into().ok()?;
    let reg = (op - 0xB8) | ((rex & 1) << 3);
    Some((reg, u64::from_le_bytes(bytes)))
}

/// Decodes a `mov [base + disp], r64` (`48/49/4C/4D 89 ...`) immediately storing `reg`.
#[inline]
fn decode_store_r64(b: &[u8], pos: usize, want_reg: u8) -> Option<(usize, u8, i32)> {
    let rex = *b.get(pos)?;
    if (rex & 0xF8) != 0x48 {
        return None;
    }
    if *b.get(pos + 1)? != 0x89 {
        return None;
    }
    let modrm = *b.get(pos + 2)?;
    let reg = ((modrm >> 3) & 7) | ((rex & 4) << 1);
    if reg != want_reg {
        return None;
    }
    let mode = modrm >> 6;
    if mode == 3 {
        return None;
    }
    let rm = modrm & 7;
    let rex_b = (rex & 1) << 3;
    let mut p = pos + 3;
    let base_reg;
    if rm == 4 {
        let sib = *b.get(p)?;
        p += 1;
        if ((sib >> 3) & 7) != 4 {
            return None;
        }
        base_reg = (sib & 7) | rex_b;
        if mode == 0 && (sib & 7) == 5 {
            return None;
        }
    } else {
        if mode == 0 && rm == 5 {
            return None;
        }
        base_reg = rm | rex_b;
    }
    let disp = match mode {
        0 => 0i32,
        1 => i32::from(*b.get(p)? as i8),
        2 => u32_le(b, p)? as i32,
        _ => return None,
    };
    p += match mode {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    Some((p - pos, base_reg, disp))
}

fn scan_text_mov_imm64(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 1 << 20;
    const OVERLAP: usize = 256;
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| s.executable) {
        let data = sec.file_slice(exe);
        if data.len() < 40 {
            continue;
        }
        let n_chunks = data.len().div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let win_end = (end + OVERLAP).min(data.len());
            let mut imms: Vec<(u64, Option<(u8, i32)>)> = Vec::with_capacity(8);
            let mut i = start;
            while i + 10 <= end {
                if found.load(Ordering::Relaxed) {
                    return None;
                }
                let Some((r0, q0)) = decode_mov_imm64(data, i) else {
                    i += 1;
                    continue;
                };
                imms.clear();
                let st0 = decode_store_r64(data, i + 10, r0).map(|(_, br, d)| (br, d));
                imms.push((q0, st0));
                let mut j = i + 10;
                let scan_limit = (i + 192).min(win_end);
                while j + 10 <= scan_limit && imms.len() < 6 {
                    if let Some((r, q)) = decode_mov_imm64(data, j) {
                        let st = decode_store_r64(data, j + 10, r).map(|(_, br, d)| (br, d));
                        imms.push((q, st));
                        j += 10;
                    } else {
                        j += 1;
                    }
                }
                if imms.len() >= 4 {
                    for w in imms.windows(4) {
                        // Sequential order
                        let mut key = [0u8; 32];
                        for (idx, &(q, _)) in w.iter().enumerate() {
                            key[idx * 8..idx * 8 + 8].copy_from_slice(&q.to_le_bytes());
                        }
                        if check_candidate(&key, 8, oracle, tested) {
                            found.store(true, Ordering::Relaxed);
                            return Some(key);
                        }
                        // Store-displacement sorted order (if all 4 had matching base register)
                        if let Some((br0, _)) = w[0].1
                            && w.iter().all(|&(_, st)| st.is_some_and(|(br, _)| br == br0))
                        {
                            let mut ordered: [(i32, u64); 4] = [
                                (w[0].1.unwrap().1, w[0].0),
                                (w[1].1.unwrap().1, w[1].0),
                                (w[2].1.unwrap().1, w[2].0),
                                (w[3].1.unwrap().1, w[3].0),
                            ];
                            ordered.sort_by_key(|&(d, _)| d);
                            if ordered.iter().enumerate().all(|(idx, &(d, _))| d == ordered[0].0 + (idx as i32) * 8) {
                                for (idx, &(_, q)) in ordered.iter().enumerate() {
                                    key[idx * 8..idx * 8 + 8].copy_from_slice(&q.to_le_bytes());
                                }
                                if check_candidate(&key, 8, oracle, tested) {
                                    found.store(true, Ordering::Relaxed);
                                    return Some(key);
                                }
                            }
                        }
                    }
                }
                i += 10;
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

// --- Strategy 4: `.text` RIP-relative 16-byte XMM / 32-byte YMM loads ---

/// Decodes a RIP-relative 16-byte XMM or 32-byte YMM load (`movups`/`movaps`/`movdqu`/`movdqa`/`vmovdqu`/`vmovups`).
/// Returns `(instruction_len, byte_width, disp32)`.
#[inline]
fn decode_rip_simd_load(b: &[u8], pos: usize) -> Option<(usize, usize, i32)> {
    let b0 = *b.get(pos)?;
    // 2-byte VEX: C5 <byte> <op> <modrm> <disp32>
    if b0 == 0xC5 {
        let v1 = *b.get(pos + 1)?;
        let op = *b.get(pos + 2)?;
        let modrm = *b.get(pos + 3)?;
        if (modrm & 0xC7) != 0x05 {
            return None;
        }
        if op == 0x10 || op == 0x28 || op == 0x6F {
            let width = if (v1 & 0x04) != 0 { 32 } else { 16 };
            let disp = u32_le(b, pos + 4)? as i32;
            return Some((8, width, disp));
        }
        return None;
    }
    // 3-byte VEX: C4 <b1> <b2> <op> <modrm> <disp32> (0F map: b1 & 0x1F == 1)
    if b0 == 0xC4 {
        let v1 = *b.get(pos + 1)?;
        let v2 = *b.get(pos + 2)?;
        let op = *b.get(pos + 3)?;
        let modrm = *b.get(pos + 4)?;
        if (v1 & 0x1F) != 1 || (modrm & 0xC7) != 0x05 {
            return None;
        }
        if op == 0x10 || op == 0x28 || op == 0x6F {
            let width = if (v2 & 0x04) != 0 { 32 } else { 16 };
            let disp = u32_le(b, pos + 5)? as i32;
            return Some((9, width, disp));
        }
        return None;
    }

    // Legacy SSE: optional prefix (66/F3/F2) + optional REX (40..4F) + 0F (10|28|6F) <modrm=xx_000_101> <disp32>
    let mut p = pos;
    if matches!(b0, 0x66 | 0xF3 | 0xF2) {
        p += 1;
    }
    if (*b.get(p)? & 0xF0) == 0x40 {
        p += 1;
    }
    if *b.get(p)? != 0x0F {
        return None;
    }
    let op = *b.get(p + 1)?;
    if op != 0x10 && op != 0x28 && op != 0x6F {
        return None;
    }
    let modrm = *b.get(p + 2)?;
    if (modrm & 0xC7) != 0x05 {
        return None;
    }
    let disp = u32_le(b, p + 3)? as i32;
    Some(((p + 7) - pos, 16, disp))
}

fn scan_text_xmm_rip(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 1 << 20;
    const OVERLAP: usize = 160;
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| s.executable) {
        let base_file_off = sec.raw as usize;
        let data = sec.file_slice(exe);
        if data.len() < 16 {
            continue;
        }
        let n_chunks = data.len().div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let win_end = (end + OVERLAP).min(data.len());
            let mut recent: Vec<(usize, [u8; 16])> = Vec::with_capacity(8);
            let mut i = start;
            while i < end {
                if found.load(Ordering::Relaxed) {
                    return None;
                }
                let Some((ilen, width, disp)) = decode_rip_simd_load(data, i) else {
                    i += 1;
                    continue;
                };
                let ins_end_off = (base_file_off + i + ilen) as u64;
                let Some(ins_end_rva) = off_to_rva(secs, ins_end_off) else {
                    i += ilen;
                    continue;
                };
                let target_rva = (ins_end_rva as i64).wrapping_add(i64::from(disp)) as u64;
                if let Some(target_off) = rva_to_off(secs, target_rva, width as u64) {
                    if width == 32 {
                        let key: [u8; 32] = exe[target_off..target_off + 32].try_into().unwrap();
                        if check_candidate(&key, 8, oracle, tested) {
                            found.store(true, Ordering::Relaxed);
                            return Some(key);
                        }
                    } else {
                        let half: [u8; 16] = exe[target_off..target_off + 16].try_into().unwrap();
                        // Also check the 32 bytes starting at target_off directly.
                        if target_off + 32 <= exe.len() {
                            let key: [u8; 32] = exe[target_off..target_off + 32].try_into().unwrap();
                            if check_candidate(&key, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(key);
                            }
                        }
                        recent.retain(|&(pos, _)| i.saturating_sub(pos) <= 96);
                        for &(_, prev) in &recent {
                            let mut k1 = [0u8; 32];
                            k1[..16].copy_from_slice(&prev);
                            k1[16..].copy_from_slice(&half);
                            if check_candidate(&k1, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(k1);
                            }
                            let mut k2 = [0u8; 32];
                            k2[..16].copy_from_slice(&half);
                            k2[16..].copy_from_slice(&prev);
                            if check_candidate(&k2, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(k2);
                            }
                        }
                        if recent.len() == 3 {
                            // 4-half XMM XOR-obfuscated pair: [v0^v1 || v2^v3] and [v0^v2 || v1^v3]
                            let (a, b, c, d) = (recent[0].1, recent[1].1, recent[2].1, half);
                            for (x0, x1) in [(xor16(a, b), xor16(c, d)), (xor16(a, c), xor16(b, d))] {
                                let mut kx = [0u8; 32];
                                kx[..16].copy_from_slice(&x0);
                                kx[16..].copy_from_slice(&x1);
                                if check_candidate(&kx, 8, oracle, tested) {
                                    found.store(true, Ordering::Relaxed);
                                    return Some(kx);
                                }
                            }
                        }
                        if recent.len() >= 4 {
                            recent.remove(0);
                        }
                        recent.push((i, half));
                    }
                }
                i += ilen;
                let _ = win_end;
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

#[inline]
fn xor16(a: [u8; 16], b: [u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = a[i] ^ b[i];
    }
    out
}

// --- Strategy 5: `.text` `mov r32, imm32` x8 and `mov byte [reg+disp], imm8` x32 ---

#[inline]
fn decode_c6_byte_store(b: &[u8], pos: usize) -> Option<(usize, u8, i32, u8)> {
    let mut p = pos;
    let mut rex_b = 0u8;
    let first = *b.get(p)?;
    if (first & 0xF0) == 0x40 {
        rex_b = (first & 1) << 3;
        p += 1;
    }
    if *b.get(p)? != 0xC6 {
        return None;
    }
    let modrm = *b.get(p + 1)?;
    if ((modrm >> 3) & 7) != 0 || (modrm >> 6) == 3 {
        return None;
    }
    let mode = modrm >> 6;
    let rm = modrm & 7;
    p += 2;
    let base_reg = if rm == 4 {
        let sib = *b.get(p)?;
        p += 1;
        if ((sib >> 3) & 7) != 4 || (mode == 0 && (sib & 7) == 5) {
            return None;
        }
        (sib & 7) | rex_b
    } else {
        if mode == 0 && rm == 5 {
            return None;
        }
        rm | rex_b
    };
    let disp = match mode {
        0 => 0i32,
        1 => i32::from(*b.get(p)? as i8),
        2 => u32_le(b, p)? as i32,
        _ => return None,
    };
    p += match mode {
        0 => 0,
        1 => 1,
        2 => 4,
        _ => 0,
    };
    let imm = *b.get(p)?;
    p += 1;
    Some((p - pos, base_reg, disp, imm))
}

#[inline]
fn decode_mov_imm32(b: &[u8], pos: usize) -> Option<(usize, u32)> {
    let b0 = *b.get(pos)?;
    if (0xB8..=0xBF).contains(&b0) {
        return Some((5, u32_le(b, pos + 1)?));
    }
    if b0 == 0x41 && (0xB8..=0xBF).contains(b.get(pos + 1)?) {
        return Some((6, u32_le(b, pos + 2)?));
    }
    None
}

fn scan_text_imm32_and_bytes(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 1 << 20;
    const OVERLAP: usize = 384;
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| s.executable) {
        let data = sec.file_slice(exe);
        if data.len() < 40 {
            continue;
        }
        let n_chunks = data.len().div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let win_end = (end + OVERLAP).min(data.len());
            let mut bstores: Vec<(i32, u8)> = Vec::with_capacity(36);
            let mut dwords: Vec<u32> = Vec::with_capacity(12);
            let mut i = start;
            while i < end {
                if found.load(Ordering::Relaxed) {
                    return None;
                }
                if let Some((ilen, base_reg, d0, v0)) = decode_c6_byte_store(data, i) {
                    bstores.clear();
                    bstores.push((d0, v0));
                    let mut j = i + ilen;
                    let limit = (i + 320).min(win_end);
                    while j < limit && bstores.len() < 34 {
                        if let Some((jl, br, d, v)) = decode_c6_byte_store(data, j)
                            && br == base_reg
                        {
                            if !bstores.iter().any(|&(od, _)| od == d) {
                                bstores.push((d, v));
                            }
                            j += jl;
                            continue;
                        }
                        j += 1;
                    }
                    if bstores.len() >= 32 {
                        bstores.sort_by_key(|&(d, _)| d);
                        for w in bstores.windows(32) {
                            let base = w[0].0;
                            if w.iter().enumerate().all(|(idx, &(d, _))| d == base + idx as i32) {
                                let mut key = [0u8; 32];
                                for (idx, &(_, v)) in w.iter().enumerate() {
                                    key[idx] = v;
                                }
                                if check_candidate(&key, 8, oracle, tested) {
                                    found.store(true, Ordering::Relaxed);
                                    return Some(key);
                                }
                            }
                        }
                        i = j.min(end);
                        continue;
                    }
                } else if let Some((ilen, imm0)) = decode_mov_imm32(data, i) {
                    dwords.clear();
                    dwords.push(imm0);
                    let mut j = i + ilen;
                    let limit = (i + 144).min(win_end);
                    while j < limit && dwords.len() < 10 {
                        if let Some((jl, imm)) = decode_mov_imm32(data, j) {
                            dwords.push(imm);
                            j += jl;
                        } else {
                            j += 1;
                        }
                    }
                    if dwords.len() >= 8 {
                        for w in dwords.windows(8) {
                            let mut key = [0u8; 32];
                            for (idx, &imm) in w.iter().enumerate() {
                                key[idx * 4..idx * 4 + 4].copy_from_slice(&imm.to_le_bytes());
                            }
                            if check_candidate(&key, 10, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(key);
                            }
                        }
                    }
                }
                i += 1;
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

// --- Strategy 6: `.rdata`/`.data` Base64 & Hex strings (ASCII + UTF-16LE) ---

#[inline]
fn is_b64_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/'
}

fn scan_data_strings(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 1 << 20;
    const OVERLAP: usize = 160;
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| !s.executable) {
        let data = sec.file_slice(exe);
        if data.len() < 44 {
            continue;
        }
        let n_chunks = data.len().div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(data.len());
            let win_end = (end + OVERLAP).min(data.len());
            let mut ascii_buf = [0u8; 64];

            for i in start..end {
                if found.load(Ordering::Relaxed) {
                    return None;
                }
                // ASCII 44-char Base64 ending in '='
                if i + 44 <= win_end && data[i + 43] == b'=' && (i == 0 || !is_b64_char(data[i - 1])) {
                    let after_ok = i + 44 == win_end || (!is_b64_char(data[i + 44]) && data[i + 44] != b'=');
                    if after_ok && data[i..i + 43].iter().all(|&c| is_b64_char(c)) {
                        let mut out = [0u8; 33];
                        if base64::engine::general_purpose::STANDARD.decode_slice(&data[i..i + 44], &mut out) == Ok(32)
                        {
                            let key: [u8; 32] = out[..32].try_into().unwrap();
                            if check_candidate(&key, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(key);
                            }
                        }
                    }
                }
                // UTF-16LE 44-char Base64 ending in "=\0"
                if i + 88 <= win_end && data[i + 86] == b'=' && data[i + 87] == 0 {
                    let mut ok = true;
                    for k in 0..43 {
                        let lo = data[i + k * 2];
                        let hi = data[i + k * 2 + 1];
                        if hi != 0 || !is_b64_char(lo) {
                            ok = false;
                            break;
                        }
                        ascii_buf[k] = lo;
                    }
                    if ok {
                        ascii_buf[43] = b'=';
                        let mut out = [0u8; 33];
                        if base64::engine::general_purpose::STANDARD.decode_slice(&ascii_buf[..44], &mut out) == Ok(32)
                        {
                            let key: [u8; 32] = out[..32].try_into().unwrap();
                            if check_candidate(&key, 8, oracle, tested) {
                                found.store(true, Ordering::Relaxed);
                                return Some(key);
                            }
                        }
                    }
                }
                // ASCII 64-char Hex
                if i + 64 <= win_end
                    && (i == 0 || !data[i - 1].is_ascii_hexdigit())
                    && (i + 64 == win_end || !data[i + 64].is_ascii_hexdigit())
                    && data[i..i + 64].iter().all(u8::is_ascii_hexdigit)
                    && let Ok(key) = decode_hex32(&data[i..i + 64])
                    && check_candidate(&key, 8, oracle, tested)
                {
                    found.store(true, Ordering::Relaxed);
                    return Some(key);
                }
                // UTF-16LE 64-char Hex
                if i + 128 <= win_end && data[i + 1] == 0 && data[i].is_ascii_hexdigit() {
                    let mut ok = true;
                    for k in 0..64 {
                        let lo = data[i + k * 2];
                        let hi = data[i + k * 2 + 1];
                        if hi != 0 || !lo.is_ascii_hexdigit() {
                            ok = false;
                            break;
                        }
                        ascii_buf[k] = lo;
                    }
                    if ok
                        && let Ok(key) = decode_hex32(&ascii_buf[..64])
                        && check_candidate(&key, 8, oracle, tested)
                    {
                        found.store(true, Ordering::Relaxed);
                        return Some(key);
                    }
                }
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

fn decode_hex32(s: &[u8]) -> std::result::Result<[u8; 32], ()> {
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(s[i * 2])?;
        let lo = hex_nibble(s[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[inline]
fn hex_nibble(b: u8) -> std::result::Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(()),
    }
}

// --- Strategy 7 & 9: Parallel raw high-entropy 32-byte data section scan ---

fn scan_data_raw(
    exe: &[u8],
    secs: &[PeSection],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
    aligned4: bool,
) -> Option<[u8; 32]> {
    const CHUNK: usize = 512 << 10;
    let min_distinct = if aligned4 { 16 } else { 20 };
    let found = AtomicBool::new(false);

    for sec in secs.iter().filter(|s| !s.executable) {
        let data = sec.file_slice(exe);
        if data.len() < 32 {
            continue;
        }
        let max_off = data.len() - 32;
        let n_chunks = (max_off + 1).div_ceil(CHUNK);
        let hit = (0..n_chunks).into_par_iter().find_map_any(|ci| {
            if found.load(Ordering::Relaxed) {
                return None;
            }
            let start = ci * CHUNK;
            let end = (start + CHUNK).min(max_off + 1);
            let mut local_tested = 0usize;
            let mut i = if aligned4 { (start + 3) & !3 } else { start };
            let step = if aligned4 { 4 } else { 1 };
            while i < end {
                if aligned4 || !i.is_multiple_of(4) {
                    let key: &[u8; 32] = data[i..i + 32].try_into().unwrap();
                    if distinct_bytes(key) >= min_distinct {
                        local_tested += 1;
                        if oracle.verify(key) {
                            tested.fetch_add(local_tested, Ordering::Relaxed);
                            found.store(true, Ordering::Relaxed);
                            return Some(*key);
                        }
                    }
                }
                i += step;
            }
            tested.fetch_add(local_tested, Ordering::Relaxed);
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    None
}

// --- Strategy 8: Generalized PFG masked key recovery ---

fn scan_pfg_generalized_masked(
    exe: &[u8],
    secs: &[PeSection],
    low_clusters: &[[u8; 32]],
    oracle: &DirIndexOracle<'_>,
    tested: &AtomicUsize,
) -> Option<[u8; 32]> {
    // Collect unique RIP-relative data targets referenced by `movsx`/`movzx` or `lea r64, [rip+disp32]` in `.text`.
    let mut mask_offs: Vec<usize> = Vec::new();
    for sec in secs.iter().filter(|s| s.executable) {
        let base_off = sec.raw as usize;
        let data = sec.file_slice(exe);
        for i in 0..data.len().saturating_sub(7) {
            let hit = (data[i] == 0x0F && (data[i + 1] == 0xBE || data[i + 1] == 0xB6) && (data[i + 2] & 0xC7) == 0x05)
                || ((data[i] == 0x48 || data[i] == 0x4C) && data[i + 1] == 0x8D && (data[i + 2] & 0xC7) == 0x05);
            if hit {
                let Some(disp) = u32_le(data, i + 3).map(|v| v as i32) else { continue };
                let Some(end_rva) = off_to_rva(secs, (base_off + i + 7) as u64) else { continue };
                let target_rva = (end_rva as i64).wrapping_add(i64::from(disp)) as u64;
                if let Some(off) = rva_to_off(secs, target_rva, 128) {
                    mask_offs.push(off);
                }
            }
        }
    }
    mask_offs.sort_unstable();
    mask_offs.dedup();

    let found = AtomicBool::new(false);
    mask_offs.par_iter().find_map_any(|&off| {
        if found.load(Ordering::Relaxed) {
            return None;
        }
        let mask = &exe[off..off + 128];
        for low in low_clusters {
            let mut k_stride4 = [0u8; 32];
            let mut k_stride1 = [0u8; 32];
            for i in 0..32 {
                k_stride4[i] = low[i] ^ mask[4 * i];
                k_stride1[i] = low[i] ^ mask[i];
            }
            if check_candidate(&k_stride4, 8, oracle, tested) {
                found.store(true, Ordering::Relaxed);
                return Some(k_stride4);
            }
            if check_candidate(&k_stride1, 8, oracle, tested) {
                found.store(true, Ordering::Relaxed);
                return Some(k_stride1);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use aes::cipher::BlockEncrypt;

    use super::*;
    use crate::toc::test_util::write_fstring;

    fn make_encrypted_dir_index(key: &[u8; 32]) -> Vec<u8> {
        let mut plain = Vec::new();
        write_fstring(&mut plain, "../../../MultiVersus/Content/");
        // 1 dir entry (root), 1 file entry, 1 string entry
        plain.extend_from_slice(&1u32.to_le_bytes());
        for v in [u32::MAX, u32::MAX, u32::MAX, 0u32] {
            plain.extend_from_slice(&v.to_le_bytes());
        }
        plain.extend_from_slice(&1u32.to_le_bytes());
        for v in [0u32, u32::MAX, 0u32] {
            plain.extend_from_slice(&v.to_le_bytes());
        }
        plain.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut plain, "Characters/Marceline/Test.uasset");
        while !plain.len().is_multiple_of(16) {
            plain.push(0);
        }
        let cipher = Aes256::new(key.into());
        for chunk in plain.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(chunk.into());
        }
        plain
    }

    /// Builds a minimal 2-section PE32+ (`.text` at RVA 0x1000 raw 0x200, `.rdata` at RVA 0x2000 raw 0x1200).
    fn build_synthetic_pe(text: &[u8], rdata: &[u8]) -> Vec<u8> {
        let mut pe = vec![0u8; 0x2200];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x86..0x88].copy_from_slice(&2u16.to_le_bytes()); // 2 sections
        pe[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes()); // opt header size

        let sec_table = 0x80 + 24 + 0xF0;
        // Section 0: .text (executable)
        pe[sec_table..sec_table + 5].copy_from_slice(b".text");
        pe[sec_table + 8..sec_table + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sec_table + 12..sec_table + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sec_table + 16..sec_table + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sec_table + 20..sec_table + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sec_table + 36..sec_table + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());

        // Section 1: .rdata (non-executable)
        let s1 = sec_table + 40;
        pe[s1..s1 + 6].copy_from_slice(b".rdata");
        pe[s1 + 8..s1 + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[s1 + 12..s1 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[s1 + 16..s1 + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[s1 + 20..s1 + 24].copy_from_slice(&0x1200u32.to_le_bytes());
        pe[s1 + 36..s1 + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes());

        pe[0x200..0x200 + text.len()].copy_from_slice(text);
        pe[0x1200..0x1200 + rdata.len()].copy_from_slice(rdata);
        pe
    }

    fn test_key() -> [u8; 32] {
        [
            0x1A, 0x2B, 0x3C, 0x4D, 0x5E, 0x6F, 0x70, 0x81, 0x92, 0xA3, 0xB4, 0xC5, 0xD6, 0xE7, 0xF8, 0x09, 0x11, 0x23,
            0x35, 0x47, 0x59, 0x6B, 0x7D, 0x8F, 0xA1, 0xB3, 0xC5, 0xD7, 0xE9, 0xFB, 0x0D, 0x1F,
        ]
    }

    #[test]
    fn finds_key_from_c7_dword_stores() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        let mut text = vec![0x90u8; 32];
        // 8 out-of-order `mov dword ptr [rsp + disp8], imm32` stores (`C7 44 24 <d8> <imm32>`)
        for &idx in &[3usize, 0, 7, 2, 5, 1, 6, 4] {
            text.extend_from_slice(&[0xC7, 0x44, 0x24, (0x20 + idx * 4) as u8]);
            text.extend_from_slice(&key[idx * 4..idx * 4 + 4]);
            text.push(0x90); // interleaved instruction
        }
        let pe = build_synthetic_pe(&text, &[]);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("text-c7-dwords"));
    }

    #[test]
    fn finds_key_from_mov_imm64_out_of_order_stores() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        let mut text = vec![0x90u8; 16];
        // 4 out-of-order `mov rax, imm64` (`48 B8`) + `mov [rcx + disp8], rax` (`48 89 41 <d8>`)
        for &idx in &[2usize, 0, 3, 1] {
            text.extend_from_slice(&[0x48, 0xB8]);
            text.extend_from_slice(&key[idx * 8..idx * 8 + 8]);
            text.extend_from_slice(&[0x48, 0x89, 0x41, (idx * 8) as u8]);
        }
        let pe = build_synthetic_pe(&text, &[]);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("text-mov-imm64"));
    }

    #[test]
    fn finds_key_from_split_xmm_rip_loads() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        // Put the two 16-byte halves at non-adjacent offsets in `.rdata` (RVA 0x2100 and RVA 0x2400).
        let mut rdata = vec![0u8; 0x500];
        rdata[0x100..0x110].copy_from_slice(&key[..16]);
        rdata[0x400..0x410].copy_from_slice(&key[16..]);

        // `.text` at RVA 0x1000:
        //   +0: movups xmm0, [rip + disp] -> target 0x2100 (end RVA = 0x1007, disp = 0x10F9)
        //   +7: movups xmm1, [rip + disp] -> target 0x2400 (end RVA = 0x100E, disp = 0x13F2)
        let mut text = Vec::new();
        text.extend_from_slice(&[0x0F, 0x10, 0x05]);
        text.extend_from_slice(&(0x2100i32 - 0x1007).to_le_bytes());
        text.extend_from_slice(&[0x0F, 0x10, 0x0D]);
        text.extend_from_slice(&(0x2400i32 - 0x100E).to_le_bytes());

        let pe = build_synthetic_pe(&text, &rdata);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("text-xmm-rip"));
    }

    #[test]
    fn finds_key_from_utf16_base64_in_rdata() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        let b64 = base64::engine::general_purpose::STANDARD.encode(key);
        let mut rdata = vec![0u8; 64];
        for b in b64.bytes() {
            rdata.push(b);
            rdata.push(0);
        }
        let pe = build_synthetic_pe(&[], &rdata);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("data-strings"));
    }

    #[test]
    fn finds_key_from_raw_rdata_constant() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        let mut rdata = vec![0u8; 128];
        rdata[64..96].copy_from_slice(&key);
        let pe = build_synthetic_pe(&[], &rdata);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("data-raw-aligned"));
    }

    #[test]
    fn finds_key_from_generalized_pfg_masked_setup() {
        let key = test_key();
        let enc = make_encrypted_dir_index(&key);
        // 128-byte mask at `.rdata` +0x100 (RVA 0x2100)
        let mut rdata = vec![0u8; 0x200];
        let mut mask = [0u8; 128];
        for (i, m) in mask.iter_mut().enumerate() {
            *m = ((i * 7 + 3) & 0x7F) as u8;
        }
        rdata[0x100..0x180].copy_from_slice(&mask);

        // `.text`: 32 `mov dword [rbp + disp8], imm32` storing masked low bytes, followed by `movsx eax, [rip+disp]`
        let mut text = Vec::new();
        for i in 0..32usize {
            let masked = key[i] ^ mask[4 * i];
            text.extend_from_slice(&[0xC7, 0x45, (-128i8 + (i as i8) * 4) as u8, masked, 0x00, 0x00, 0x00]);
        }
        let movsx_pos = text.len();
        let end_rva = 0x1000i32 + (movsx_pos + 7) as i32;
        text.extend_from_slice(&[0x0F, 0xBE, 0x05]);
        text.extend_from_slice(&(0x2100i32 - end_rva).to_le_bytes());

        let pe = build_synthetic_pe(&text, &rdata);
        let rep = find_key_in_exe_bytes(&pe, &enc).unwrap();
        assert_eq!(rep.key.as_ref().map(|k| k.0), Some(key));
        assert_eq!(rep.strategy, Some("pfg-generalized-masked"));
    }
}
