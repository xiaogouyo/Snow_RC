use super::*;
use sha2::{Digest, Sha256};

fn path(origin: &str) -> Result<PathBuf> {
    let server = Sha256::digest(origin.as_bytes());
    Ok(data_folder()?.join(format!("verification-{server:x}.dpapi")))
}

pub(super) fn load(origin: &str) -> Result<Option<String>> {
    let bytes = match fs::read(path(origin)?) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value = String::from_utf8(dpapi(&bytes, false)?)?;
    ensure!(
        snow_rc::protocol::valid_verification(&value),
        "保存的验证码格式无效"
    );
    Ok(Some(value))
}

pub(super) fn save(origin: &str, verification: Option<&str>) -> Result<()> {
    let file = path(origin)?;
    let Some(value) = verification else {
        return match fs::remove_file(file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        };
    };
    ensure!(
        snow_rc::protocol::valid_verification(value),
        "验证码须为 8 位数字或 A–F"
    );
    let encrypted = dpapi(value.as_bytes(), true)?;
    let folder = file.parent().context("找不到验证码目录")?;
    fs::create_dir_all(folder)?;
    let temp = folder.join(format!("verification-{}.tmp", uuid::Uuid::new_v4()));
    let result = fs::write(&temp, encrypted).and_then(|_| fs::rename(&temp, file));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_verification_is_protected_replaceable_and_scoped_to_origin() -> Result<()> {
        let origin = format!("https://{}.example.test", uuid::Uuid::new_v4());
        save(&origin, Some("1234ABCD"))?;
        assert_eq!(load(&origin)?.as_deref(), Some("1234ABCD"));
        assert!(
            !fs::read(path(&origin)?)?
                .windows(8)
                .any(|w| w == b"1234ABCD")
        );
        assert!(load(&format!("{origin}:8443"))?.is_none());
        save(&origin, Some("FEED1234"))?;
        assert_eq!(load(&origin)?.as_deref(), Some("FEED1234"));
        save(&origin, None)?;
        assert!(load(&origin)?.is_none());
        Ok(())
    }
}
