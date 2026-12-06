//! Machine-scoped device identity. Created once by the elevated install step,
//! reused by every reinstall and upgrade, and only removed by an explicit
//! "delete local data and revoke this device" uninstall.
//! The raw key never leaves ProgramData: the login installation value is an
//! HMAC over it, so a copied value alone cannot take over this machine's
//! device record.
use super::*;
use hmac::{Hmac, Mac};

const FOLDER: &str = "SnowRC/Identity";
const FILE: &str = "identity.json";
const VERSION: u32 = 1;
/// DPAPI entropy binds the blob to this feature and blocks a dragged-along copy.
const ENTROPY: &[u8] = b"SnowRC-device-identity-v1";

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    device: String,
    /// Hex of DPAPI(LocalMachine) over the raw 32-byte key.
    key: String,
    #[serde(default)]
    created: u64,
}

pub(super) struct Identity {
    pub device: String,
    key: Vec<u8>,
}

pub(super) fn folder() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("ProgramData").context("无法定位 %ProgramData%")?,
    )
    .join(FOLDER))
}

pub(super) fn path() -> Result<PathBuf> {
    Ok(folder()?.join(FILE))
}

fn machine_dpapi(bytes: &[u8], protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
            CryptProtectData, CryptUnprotectData,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    unsafe {
        let flags = CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE;
        let success = if protect {
            CryptProtectData(
                &input,
                null(),
                &mut entropy,
                null(),
                null(),
                flags,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                &mut entropy,
                null(),
                null(),
                flags,
                &mut output,
            )
        };
        if success == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let decoded = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(decoded)
    }
}

fn decode(bytes: &[u8]) -> Result<Identity> {
    let stored: Stored = serde_json::from_slice(bytes).context("设备身份文件损坏")?;
    ensure!(stored.version == VERSION, "设备身份版本不受支持");
    ensure!(
        stored.device.len() == 36 && uuid::Uuid::parse_str(&stored.device).is_ok(),
        "设备身份标识无效"
    );
    let sealed = hex_decode(&stored.key).context("设备身份密钥格式无效")?;
    let key = machine_dpapi(&sealed, false).context("设备身份密钥无法解密")?;
    ensure!(key.len() == 32, "设备身份密钥长度无效");
    Ok(Identity {
        device: stored.device,
        key,
    })
}

fn is_link(path: &Path) -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    Ok(fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0)
}

pub(super) fn load() -> Result<Identity> {
    let path = path()?;
    ensure!(!path.exists() || !is_link(&path)?, "设备身份文件不能是链接");
    decode(&fs::read(&path).context("尚未生成设备身份")?)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(value: &str) -> Result<Vec<u8>> {
    ensure!(
        !value.is_empty() && value.len() % 2 == 0 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "十六进制内容无效"
    );
    (0..value.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).map_err(Into::into))
        .collect()
}

fn random_key() -> Vec<u8> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut key = vec![0u8; 32];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            key.as_mut_ptr(),
            key.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        return key;
    }
    // Never fall back to a constant: two UUIDs still give 32 machine-unique bytes.
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
        .bytes()
        .take(32)
        .collect()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let temporary = path.with_extension("new");
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&temporary, path)?;
    Ok(())
}

/// Create the identity when this machine has none. Needs an elevated context
/// because ProgramData is not user-writable. Idempotent: an existing identity is
/// returned untouched, so reinstall and upgrade never rotate the device.
pub(super) fn ensure() -> Result<Identity> {
    if let Ok(identity) = load() {
        return Ok(identity);
    }
    let folder = folder()?;
    fs::create_dir_all(&folder)?;
    let identity = Identity {
        device: uuid::Uuid::new_v4().to_string(),
        key: random_key(),
    };
    let sealed = machine_dpapi(&identity.key, true)?;
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let bytes = serde_json::to_vec(&Stored {
        version: VERSION,
        device: identity.device.clone(),
        key: hex_encode(&sealed),
        created,
    })?;
    write_atomic(&path()?, &bytes)?;
    crate::diagnostics::event(
        "INFO",
        "device_identity",
        None,
        "created",
        &identity.device,
    );
    Ok(identity)
}

/// Login installation value: stable per (machine key, device, origin), and only
/// derivable while the identity file is present. The server keys its device
/// reuse on this value, so a reinstall keeps the same device record.
pub(super) fn installation(origin: &str) -> Option<String> {
    let identity = load().ok()?;
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&identity.key).ok()?;
    mac.update(b"SnowRC-installation-v1|");
    mac.update(origin.as_bytes());
    mac.update(b"|");
    mac.update(identity.device.as_bytes());
    let digest = mac.finalize().into_bytes();
    Some(hex_encode(&digest)[..32].to_owned())
}

/// Delete the identity. Only the full-uninstall path calls this, after the
/// server has been asked to revoke the device.
pub(super) fn purge() -> Result<()> {
    let path = path()?;
    if path.exists() {
        ensure!(!is_link(&path)?, "设备身份文件不能是链接");
        fs::remove_file(&path)?;
    }
    let folder = folder()?;
    // Only the two directories this feature owns, and only when empty.
    for directory in [Some(folder.clone()), folder.parent().map(Path::to_path_buf)]
        .into_iter()
        .flatten()
    {
        if directory.exists() && fs::read_dir(&directory)?.next().is_none() {
            let _ = fs::remove_dir(&directory);
        }
    }
    Ok(())
}

fn revoke_saved_device() -> Result<String> {
    let folder = data_folder()?;
    let saved: SavedDevice = serde_json::from_slice(&dpapi(
        &fs::read(folder.join("desktop-device.dpapi")).context("本机未登录，无法在线注销")?,
        false,
    )?)?;
    let device = saved.credentials.device.clone();
    let backend = client(&saved.origin, Some(saved.credentials), saved.access_code)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        backend
            .change(Request::RevokeDevice {
                device: device.clone(),
            })
            .await
    })?;
    Ok(device)
}

/// Fixed maintenance entry points used by the installer and uninstaller:
/// `--snowrc-revoke-device` (exit 0 = revoked, 4 = not possible right now) and
/// `--snowrc-device-identity <ensure|purge|path>`. No caller-supplied path.
pub(crate) fn entry() -> Result<bool> {
    match std::env::args().nth(1).as_deref() {
        Some("--snowrc-revoke-device") => {
            ensure!(std::env::args_os().len() == 2, "注销参数无效");
            match revoke_saved_device() {
                Ok(device) => {
                    println!("{device}");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("{error:#}");
                    std::process::exit(4);
                }
            }
        }
        Some("--snowrc-device-identity") => {
            ensure!(std::env::args_os().len() == 3, "设备身份参数无效");
            match std::env::args().nth(2).unwrap_or_default().as_str() {
                "ensure" => println!("{}", ensure()?.device),
                "purge" => purge()?,
                "path" => println!("{}", path()?.display()),
                _ => bail!("设备身份参数无效"),
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
