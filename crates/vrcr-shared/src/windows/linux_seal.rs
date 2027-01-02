use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use aws_lc_rs::{hkdf, rand};

const SEAL_MAGIC: &[u8; 8] = b"VRCRDP01";
const SEAL_SALT: &[u8] = b"vrcresolver-linux-dpapi-v1";
const KEY_LEN: usize = 32;
const KEY_FILE_NAME: &str = ".seal_key";

struct KeyLength(usize);

impl hkdf::KeyType for KeyLength {
    fn len(&self) -> usize {
        self.0
    }
}

fn current_uid() -> u32 {
    // SAFETY: geteuid is a thread-safe POSIX call requiring no arguments.
    unsafe { libc::geteuid() }
}

fn read_machine_id() -> Vec<u8> {
    for candidate in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(text) = fs::read_to_string(candidate) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.as_bytes().to_vec();
            }
        }
    }
    Vec::new()
}

fn seal_dir() -> io::Result<PathBuf> {
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(config).join("vrcresolver"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home).join(".config").join("vrcresolver"));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "neither XDG_CONFIG_HOME nor HOME is set for Linux key sealing",
    ))
}

fn ensure_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    if let Err(error) = DirBuilder::new().recursive(true).mode(0o700).create(dir)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let metadata = fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() || metadata.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Linux key sealing directory is not an owned directory",
        ));
    }
    if (metadata.mode() & 0o077) != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn read_existing_key(path: &Path, uid: u32) -> io::Result<[u8; KEY_LEN]> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != uid || (metadata.mode() & 0o077) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Linux seal key has unexpected ownership or permissions",
        ));
    }
    let mut bytes = Vec::with_capacity(KEY_LEN + 1);
    let limit = u64::try_from(KEY_LEN + 1).unwrap_or(u64::MAX);
    file.take(limit).read_to_end(&mut bytes)?;
    <[u8; KEY_LEN]>::try_from(bytes.as_slice()).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid seal key: {error}"),
        )
    })
}

fn load_or_create_key(dir: &Path, uid: u32, create: bool) -> io::Result<[u8; KEY_LEN]> {
    let path = dir.join(KEY_FILE_NAME);
    match read_existing_key(&path, uid) {
        Ok(key) => return Ok(key),
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {}
        Err(error) => return Err(error),
    }
    ensure_private_dir(dir, uid)?;
    let mut secret = [0u8; KEY_LEN];
    rand::fill(&mut secret)
        .map_err(|error| io::Error::other(format!("generate Linux seal key: {error}")))?;
    let mut nonce = [0u8; 8];
    rand::fill(&mut nonce)
        .map_err(|error| io::Error::other(format!("generate temp suffix: {error}")))?;
    let temp = dir.join(format!(
        "{KEY_FILE_NAME}.{}.{}.tmp",
        std::process::id(),
        hex::encode(nonce)
    ));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(&secret)?;
            file.flush()
        });
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    let linked = fs::hard_link(&temp, &path);
    let _ = fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(secret),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_existing_key(&path, uid),
        Err(error) => Err(error),
    }
}

fn derive_aead_key(
    secret: &[u8; KEY_LEN],
    machine_id: &[u8],
    uid: u32,
) -> io::Result<RandomizedNonceKey> {
    let uid_bytes = uid.to_le_bytes();
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, SEAL_SALT);
    let prk = salt.extract(secret);
    let info = [b"uid:".as_slice(), &uid_bytes, b"|machine:", machine_id];
    let okm = prk
        .expand(&info, KeyLength(KEY_LEN))
        .map_err(|error| io::Error::other(format!("expand Linux seal key: {error}")))?;
    let mut derived = [0u8; KEY_LEN];
    okm.fill(&mut derived)
        .map_err(|error| io::Error::other(format!("fill Linux seal key: {error}")))?;
    RandomizedNonceKey::new(&AES_256_GCM, &derived)
        .map_err(|error| io::Error::other(format!("initialize AES-GCM seal key: {error}")))
}

fn aad_bytes(uid: u32) -> [u8; 12] {
    let mut output = [0u8; 12];
    output[..8].copy_from_slice(SEAL_MAGIC);
    output[8..].copy_from_slice(&uid.to_le_bytes());
    output
}

pub fn dpapi_protect(data: &[u8]) -> io::Result<Vec<u8>> {
    let uid = current_uid();
    let dir = seal_dir()?;
    let secret = load_or_create_key(&dir, uid, true)?;
    let machine_id = read_machine_id();
    let key = derive_aead_key(&secret, &machine_id, uid)?;
    let aad = aad_bytes(uid);
    let mut payload = data.to_vec();
    let nonce = key
        .seal_in_place_append_tag(Aad::from(aad), &mut payload)
        .map_err(|error| io::Error::other(format!("seal Linux secret: {error}")))?;
    let mut output = Vec::with_capacity(SEAL_MAGIC.len() + NONCE_LEN + payload.len());
    output.extend_from_slice(SEAL_MAGIC);
    output.extend_from_slice(nonce.as_ref());
    output.extend_from_slice(&payload);
    Ok(output)
}

pub fn dpapi_unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
    let min_len = SEAL_MAGIC.len() + NONCE_LEN + AES_256_GCM.tag_len();
    if data.len() < min_len || &data[..SEAL_MAGIC.len()] != SEAL_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "input is not a valid Linux sealed secret",
        ));
    }
    let uid = current_uid();
    let dir = seal_dir()?;
    let secret = load_or_create_key(&dir, uid, false)?;
    let machine_id = read_machine_id();
    let key = derive_aead_key(&secret, &machine_id, uid)?;
    let nonce_end = SEAL_MAGIC.len() + NONCE_LEN;
    let nonce_bytes =
        <[u8; NONCE_LEN]>::try_from(&data[SEAL_MAGIC.len()..nonce_end]).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid nonce: {error}"),
            )
        })?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let aad = aad_bytes(uid);
    let mut payload = data[nonce_end..].to_vec();
    let plaintext = key
        .open_in_place(nonce, Aad::from(aad), &mut payload)
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unseal Linux secret failed: {error}"),
            )
        })?;
    Ok(plaintext.to_vec())
}
