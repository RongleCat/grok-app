//! Publish session API credentials and queued prompts in one filesystem operation.
use std::fs;
use std::io::Write;
use std::path::Path;

use super::EndpointFile;

pub(super) fn publish_endpoint(path: &Path, ep: &EndpointFile) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(ep).map_err(|e| e.to_string())?;
    replace(path, &body)
}

// A client may read as soon as the path exists. Restrict access before
// writing the first byte and publish only after closing the complete file.
pub(super) fn replace(path: &Path, body: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|e| e.to_string())?;
    let written = file.write_all(body).and_then(|_| file.sync_all());
    drop(file);
    written.and_then(|_| fs::rename(&tmp, path)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_replacement_leaves_the_previous_snapshot_intact() {
        let dir = std::env::temp_dir().join(format!("session-api-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("session-api.json");
        let previous = dir.join("previous");
        let mut ep = EndpointFile {
            url: "http://127.0.0.1:12345".into(),
            token: "first".into(),
            pid: Some(1),
        };
        publish_endpoint(&path, &ep).unwrap();
        // Keep a reference to the original file. Truncating it in place
        // would also change this link, even without a concurrent reader.
        fs::hard_link(&path, &previous).unwrap();
        ep.pid = Some(2);
        ep.token = "second".into();
        publish_endpoint(&path, &ep).unwrap();
        for (file, pid, token) in [(&previous, 1, "first"), (&path, 2, "second")] {
            let snapshot: EndpointFile = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(snapshot.pid, Some(pid));
            assert_eq!(snapshot.token, token);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    fs::metadata(file).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        let blocked = dir.join("blocked");
        fs::create_dir(&blocked).unwrap();
        assert!(publish_endpoint(&blocked, &ep).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
