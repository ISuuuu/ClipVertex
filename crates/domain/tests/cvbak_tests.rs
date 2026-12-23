use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use domain::cvbak::{
    extract_tar_safely, inspect_cvbak_file, inspect_tar_entries, pack_directory_to_tar,
    read_cvbak_payload, validate_archive_entry_name, write_cvbak_file, CvbakHeader,
    FullBackupManifest, CVBAK_FORMAT_VERSION, CVBAK_MAGIC, DEFAULT_PBKDF2_ROUNDS,
    MAX_CVBAK_HEADER_BYTES, MAX_PBKDF2_ROUNDS, MIN_PBKDF2_ROUNDS,
};
use domain::CoreError;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "clipvertex_cvbak_{prefix}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_manifest() -> FullBackupManifest {
    FullBackupManifest {
        format_version: CVBAK_FORMAT_VERSION,
        app_version: "0.2.2".to_string(),
        exported_at: "2026-12-23T02:45:00Z".to_string(),
        encryption: "none".to_string(),
        total_count: 12,
        text_count: 8,
        image_count: 3,
        file_count: 1,
        resource_bytes: 4096,
    }
}

fn build_raw_cvbak(header_json: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + header_json.len() + payload.len());
    out.extend_from_slice(CVBAK_MAGIC);
    out.extend_from_slice(&(header_json.len() as u32).to_le_bytes());
    out.extend_from_slice(header_json);
    out.extend_from_slice(payload);
    out
}

fn build_ustar_header(name: &str, size: u64, typeflag: u8, linkname: &str) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let name_bytes = name.as_bytes();
    hdr[..name_bytes.len()].copy_from_slice(name_bytes);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{size:011o}\0");
    hdr[124..136].copy_from_slice(size_oct.as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = typeflag;
    let link_bytes = linkname.as_bytes();
    hdr[157..157 + link_bytes.len()].copy_from_slice(link_bytes);
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let chksum: u32 = hdr.iter().map(|&b| b as u32).sum();
    let chksum_oct = format!("{chksum:06o}\0 ");
    hdr[148..156].copy_from_slice(chksum_oct.as_bytes());
    hdr
}

fn write_tar_with_single_entry(
    path: &PathBuf,
    name: &str,
    data: &[u8],
    typeflag: u8,
    linkname: &str,
) {
    let mut buf = Vec::new();
    let hdr = build_ustar_header(name, data.len() as u64, typeflag, linkname);
    buf.extend_from_slice(&hdr);
    if !data.is_empty() {
        buf.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        buf.resize(buf.len() + pad, 0);
    }
    buf.resize(buf.len() + 1024, 0);
    fs::write(path, buf).expect("write synthetic tar");
}

#[test]
fn plaintext_container_roundtrip_and_preview() {
    let tmp = TempDir::new("plain");
    let file = tmp.path().join("backup.cvbak");
    let payload = b"fake-tar-payload-bytes-0123456789";

    write_cvbak_file(&file, payload, sample_manifest(), None).expect("write plaintext cvbak");

    let info = inspect_cvbak_file(&file).expect("inspect plaintext cvbak");
    assert!(!info.encrypted);
    assert_eq!(info.header.format_version, CVBAK_FORMAT_VERSION);
    assert_eq!(info.header.encryption, "none");
    assert!(info.header.salt.is_empty());
    assert!(info.header.nonce.is_empty());
    assert_eq!(info.header.pbkdf2_rounds, DEFAULT_PBKDF2_ROUNDS);
    assert_eq!(info.header.manifest.total_count, 12);

    let (header, got) = read_cvbak_payload(&file, None).expect("read plaintext cvbak");
    assert_eq!(header, info.header);
    assert_eq!(got, payload);

    // Atomic overwrite works cleanly too.
    let updated = b"second-payload";
    write_cvbak_file(&file, updated, sample_manifest(), None).expect("overwrite cvbak");
    let (_, got2) = read_cvbak_payload(&file, None).expect("read overwritten cvbak");
    assert_eq!(got2, updated);
}

#[test]
fn encrypted_container_roundtrip_preview_and_auth_failures() {
    let tmp = TempDir::new("enc");
    let file = tmp.path().join("secret.cvbak");
    let payload = b"sensitive-clipboard-tar-payload";

    // Empty password rejected.
    let err = write_cvbak_file(&file, payload, sample_manifest(), Some(""))
        .expect_err("empty password must fail");
    assert!(matches!(err, CoreError::InvalidInput(_)));

    write_cvbak_file(&file, payload, sample_manifest(), Some("S3cure!Passw0rd"))
        .expect("write encrypted cvbak");

    // Preview does not require a password.
    let info = inspect_cvbak_file(&file).expect("inspect encrypted cvbak");
    assert!(info.encrypted);
    assert_eq!(info.header.encryption, "password");
    assert_eq!(info.header.manifest.encryption, "password");
    assert_eq!(info.header.manifest.total_count, 12);
    assert_eq!(info.header.salt.len(), 32);
    assert_eq!(info.header.nonce.len(), 24);
    assert_eq!(info.header.pbkdf2_rounds, DEFAULT_PBKDF2_ROUNDS);

    // Missing password rejected.
    assert!(matches!(
        read_cvbak_payload(&file, None),
        Err(CoreError::Crypto(_))
    ));
    // Empty password rejected.
    assert!(matches!(
        read_cvbak_payload(&file, Some("")),
        Err(CoreError::Crypto(_))
    ));
    // Wrong password rejected.
    assert!(matches!(
        read_cvbak_payload(&file, Some("WrongPassword1")),
        Err(CoreError::Crypto(_))
    ));

    // Correct password succeeds.
    let (hdr, plain) =
        read_cvbak_payload(&file, Some("S3cure!Passw0rd")).expect("decrypt encrypted cvbak");
    assert_eq!(hdr, info.header);
    assert_eq!(plain, payload);

    // Tampering header JSON (manifest count) must break AAD authentication.
    let raw = fs::read(&file).expect("read raw cvbak");
    let hdr_len = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
    let mut tampered_hdr: CvbakHeader =
        serde_json::from_slice(&raw[10..10 + hdr_len]).expect("parse header");
    tampered_hdr.manifest.total_count = 999;
    let tampered_hdr_bytes = serde_json::to_vec(&tampered_hdr).expect("serialize header");
    let tampered = build_raw_cvbak(&tampered_hdr_bytes, &raw[10 + hdr_len..]);
    let tampered_path = tmp.path().join("tampered.cvbak");
    fs::write(&tampered_path, tampered).expect("write tampered cvbak");
    assert!(matches!(
        read_cvbak_payload(&tampered_path, Some("S3cure!Passw0rd")),
        Err(CoreError::Crypto(_))
    ));
}

#[test]
fn rejects_bad_magic_header_len_and_pbkdf2_rounds() {
    let tmp = TempDir::new("bounds");

    // Bad magic.
    let bad_magic = tmp.path().join("bad_magic.cvbak");
    fs::write(&bad_magic, b"CVBAK1\x02\x00\x00\x00{}").unwrap();
    assert!(matches!(
        inspect_cvbak_file(&bad_magic),
        Err(CoreError::InvalidInput(_))
    ));

    // Header length larger than 1 MiB.
    let huge_hdr = tmp.path().join("huge_hdr.cvbak");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(CVBAK_MAGIC);
    bytes.extend_from_slice(&((MAX_CVBAK_HEADER_BYTES as u32) + 1).to_le_bytes());
    fs::write(&huge_hdr, bytes).unwrap();
    assert!(matches!(
        inspect_cvbak_file(&huge_hdr),
        Err(CoreError::InvalidInput(_))
    ));

    // PBKDF2 rounds below min and above max.
    for bad_rounds in [0u32, MIN_PBKDF2_ROUNDS - 1, MAX_PBKDF2_ROUNDS + 1] {
        let hdr = CvbakHeader {
            format_version: CVBAK_FORMAT_VERSION,
            encryption: "none".to_string(),
            salt: String::new(),
            nonce: String::new(),
            pbkdf2_rounds: bad_rounds,
            manifest: sample_manifest(),
        };
        let path = tmp.path().join(format!("rounds_{bad_rounds}.cvbak"));
        fs::write(
            &path,
            build_raw_cvbak(&serde_json::to_vec(&hdr).unwrap(), b""),
        )
        .unwrap();
        assert!(matches!(
            inspect_cvbak_file(&path),
            Err(CoreError::InvalidInput(_))
        ));
    }
}

#[test]
fn validates_archive_entry_whitelist_and_rejects_traversal() {
    // Allowed entries.
    assert_eq!(
        validate_archive_entry_name("manifest.json").unwrap(),
        "manifest.json"
    );
    assert_eq!(
        validate_archive_entry_name("clipboard.db").unwrap(),
        "clipboard.db"
    );
    assert_eq!(
        validate_archive_entry_name("settings.json").unwrap(),
        "settings.json"
    );
    assert_eq!(validate_archive_entry_name("images/").unwrap(), "images");
    assert_eq!(
        validate_archive_entry_name("images/abc123.png").unwrap(),
        "images/abc123.png"
    );
    assert_eq!(
        validate_archive_entry_name("app-icons/notepad.exe.png").unwrap(),
        "app-icons/notepad.exe.png"
    );
    assert_eq!(
        validate_archive_entry_name("file-icons/测试 file.png").unwrap(),
        "file-icons/测试 file.png"
    );

    // Rejected entries.
    let invalid = [
        "",
        "evil.exe",
        "other/file.png",
        "images/sub/nested.png",
        "images/a.png/",
        "../manifest.json",
        "images/../clipboard.db",
        "images/..",
        "images/.",
        "images\\a.png",
        "..\\evil.txt",
        "/manifest.json",
        "\\manifest.json",
        "C:/Windows/win.ini",
        "C:evil.txt",
        "manifest.json:ads",
        "images/a.png:$DATA",
        "images/bad\0name.png",
        "images/bad\nname.png",
        "images/CON.png",
        "images/trail.",
    ];
    for entry in invalid {
        assert!(
            validate_archive_entry_name(entry).is_err(),
            "expected entry to be rejected: {entry:?}"
        );
    }
}

#[test]
fn real_tar_pack_inspect_and_safe_extract_roundtrip() {
    let tmp = TempDir::new("tar");
    let stage = tmp.path().join("stage");
    fs::create_dir_all(stage.join("images")).unwrap();
    fs::create_dir_all(stage.join("app-icons")).unwrap();
    fs::write(stage.join("manifest.json"), b"{\"ok\":true}").unwrap();
    fs::write(stage.join("clipboard.db"), b"sqlite-placeholder").unwrap();
    fs::write(stage.join("settings.json"), b"{\"theme\":\"dark\"}").unwrap();
    fs::write(stage.join("images/测试 file.png"), b"PNGDATA").unwrap();
    fs::write(stage.join("app-icons/app.png"), b"ICONDATA").unwrap();

    let tar_file = tmp.path().join("backup.tar");
    pack_directory_to_tar(&stage, &tar_file).expect("pack tar");

    let entries = inspect_tar_entries(&tar_file).expect("inspect tar");
    assert!(entries.contains(&"manifest.json".to_string()));
    assert!(entries.contains(&"clipboard.db".to_string()));
    assert!(entries.contains(&"settings.json".to_string()));
    assert!(entries.contains(&"images/测试 file.png".to_string()));
    assert!(entries.contains(&"app-icons/app.png".to_string()));

    // Exceeding max_total_bytes fails and cleans dest_dir.
    let small_dest = tmp.path().join("dest_small");
    assert!(extract_tar_safely(&tar_file, &small_dest, 10).is_err());
    assert!(!small_dest.exists());

    // Normal safe extraction succeeds.
    let dest = tmp.path().join("dest");
    extract_tar_safely(&tar_file, &dest, 1024 * 1024).expect("safe extract");
    assert_eq!(
        fs::read(dest.join("manifest.json")).unwrap(),
        b"{\"ok\":true}"
    );
    assert_eq!(
        fs::read(dest.join("images/测试 file.png")).unwrap(),
        b"PNGDATA"
    );
    assert_eq!(
        fs::read(dest.join("app-icons/app.png")).unwrap(),
        b"ICONDATA"
    );
}

#[test]
fn inspect_tar_rejects_symlink_hardlink_and_traversal_entries() {
    let tmp = TempDir::new("tar_evil");

    let symlink_tar = tmp.path().join("symlink.tar");
    write_tar_with_single_entry(
        &symlink_tar,
        "images/link.png",
        b"",
        b'2',
        "C:/Windows/win.ini",
    );
    assert!(inspect_tar_entries(&symlink_tar).is_err());

    let hardlink_tar = tmp.path().join("hardlink.tar");
    write_tar_with_single_entry(&hardlink_tar, "images/hard.png", b"", b'1', "manifest.json");
    assert!(inspect_tar_entries(&hardlink_tar).is_err());

    let traversal_tar = tmp.path().join("traversal.tar");
    write_tar_with_single_entry(&traversal_tar, "../evil.txt", b"boom", b'0', "");
    assert!(inspect_tar_entries(&traversal_tar).is_err());
}

#[test]
fn rejects_disallowed_extensions_and_compressed_or_corrupt_tar_headers() {
    assert!(validate_archive_entry_name("images/drop.exe").is_err());
    assert!(validate_archive_entry_name("app-icons/evil.dll").is_err());
    assert!(validate_archive_entry_name("file-icons/noext").is_err());
    assert!(validate_archive_entry_name("sounds/cue.mp3").is_err());
    assert_eq!(
        validate_archive_entry_name("sounds/cue.wav").expect("allow wav"),
        "sounds/cue.wav"
    );

    let tmp = TempDir::new("tar_bomb");
    let gz_fake = tmp.path().join("fake.tar.gz");
    let mut gz_bytes = vec![0x1f, 0x8b, 0x08, 0x00];
    gz_bytes.resize(1024, 0);
    fs::write(&gz_fake, gz_bytes).expect("write fake gzip");
    assert!(inspect_tar_entries(&gz_fake).is_err());

    let bad_chksum = tmp.path().join("bad_chksum.tar");
    let mut hdr = build_ustar_header("manifest.json", 0, b'0', "");
    hdr[0] ^= 0xff; // break POSIX checksum
    let mut bytes = Vec::from(hdr);
    bytes.resize(1536, 0);
    fs::write(&bad_chksum, bytes).expect("write bad chksum");
    assert!(inspect_tar_entries(&bad_chksum).is_err());
}

fn write_tar_with_entries(path: &PathBuf, entries: &[(&str, &[u8], u8)]) {
    let mut buf = Vec::new();
    for &(name, data, typeflag) in entries {
        let hdr = build_ustar_header(name, data.len() as u64, typeflag, "");
        buf.extend_from_slice(&hdr);
        if !data.is_empty() {
            buf.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            buf.resize(buf.len() + pad, 0);
        }
    }
    buf.resize(buf.len() + 1024, 0);
    fs::write(path, buf).expect("write multi-entry synthetic tar");
}

#[test]
fn long_utf8_filename_tar_roundtrip() {
    let tmp = TempDir::new("tar_long_utf8");
    let stage = tmp.path().join("stage");
    fs::create_dir_all(stage.join("images")).unwrap();
    fs::write(stage.join("manifest.json"), b"{\"ok\":true}").unwrap();

    // >100 UTF-8 bytes to exercise GNU LongName ('L') extension header, while <=255 bytes.
    let long_file_name = format!("{}.png", "中文图片名称".repeat(8));
    assert!(long_file_name.len() > 100 && long_file_name.len() <= 255);
    let expected_entry = format!("images/{long_file_name}");
    let content = b"LONG-UTF8-PNG-PAYLOAD";
    fs::write(stage.join(&expected_entry), content).unwrap();

    let tar_file = tmp.path().join("long.tar");
    pack_directory_to_tar(&stage, &tar_file).expect("pack long utf8 tar");

    let entries = inspect_tar_entries(&tar_file).expect("inspect long utf8 tar");
    assert!(entries.contains(&expected_entry));

    let dest = tmp.path().join("dest");
    extract_tar_safely(&tar_file, &dest, 1024 * 1024).expect("extract long utf8 tar");
    assert_eq!(fs::read(dest.join(&expected_entry)).unwrap(), content);
}

#[test]
fn rejects_mismatched_entry_types_and_duplicate_entries() {
    let tmp = TempDir::new("tar_mismatch_dup");

    let file_as_dir = tmp.path().join("manifest_dir.tar");
    write_tar_with_single_entry(&file_as_dir, "manifest.json", b"", b'5', "");
    assert!(matches!(
        inspect_tar_entries(&file_as_dir),
        Err(CoreError::InvalidInput(_))
    ));
    let dest = tmp.path().join("dest_manifest_dir");
    assert!(extract_tar_safely(&file_as_dir, &dest, 1024 * 1024).is_err());
    assert!(!dest.exists());

    let dir_as_file = tmp.path().join("images_file.tar");
    write_tar_with_single_entry(&dir_as_file, "images", b"not-a-dir", b'0', "");
    assert!(matches!(
        inspect_tar_entries(&dir_as_file),
        Err(CoreError::InvalidInput(_))
    ));

    let dup_exact = tmp.path().join("dup_exact.tar");
    write_tar_with_entries(
        &dup_exact,
        &[
            ("manifest.json", b"{}", b'0'),
            ("manifest.json", b"{}", b'0'),
        ],
    );
    assert!(matches!(
        inspect_tar_entries(&dup_exact),
        Err(CoreError::InvalidInput(_))
    ));

    let dup_case = tmp.path().join("dup_case.tar");
    write_tar_with_entries(
        &dup_case,
        &[
            ("images/Dup.png", b"A", b'0'),
            ("images/dup.png", b"B", b'0'),
        ],
    );
    assert!(matches!(
        inspect_tar_entries(&dup_case),
        Err(CoreError::InvalidInput(_))
    ));
}
