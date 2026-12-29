//! Persistent identity and pairing store shared by all native clients.
//!
//! Files live inside the path supplied by the host application (`Options::config_dir`):
//! - `identity.pem`: this device's self-signed certificate and private key
//! - `paired.json`: fingerprints of devices whose transfers are auto-accepted
//! - `config.json`: host-managed settings snapshot

use anyhow::Context;
use localsend::crypto::cert::fingerprint_from_cert_der;
use localsend::http::dto_v2::RegisterDtoV2;
use localsend::http::server::TlsConfig;
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, PROTOCOL_VERSION_V2, ProtocolType};
use localsend::multicast::MulticastDevice;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Device category reported to peers during discovery.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Desktop,
    #[default]
    Mobile,
    Headless,
}

impl DeviceKind {
    pub fn as_model(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Mobile => "Mobile",
            Self::Headless => "CLI",
        }
    }

    pub fn as_type(self) -> DeviceType {
        match self {
            Self::Desktop => DeviceType::Desktop,
            Self::Mobile => DeviceType::Mobile,
            Self::Headless => DeviceType::Headless,
        }
    }
}

/// Startup options supplied by the native host application.
#[derive(Clone, Debug)]
pub struct Options {
    pub config_dir: PathBuf,
    pub alias: Option<String>,
    pub port: Option<u16>,
    pub destination: Option<PathBuf>,
    pub device_kind: DeviceKind,
}

impl Options {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            config_dir,
            alias: None,
            port: None,
            destination: None,
            device_kind: DeviceKind::Desktop,
        }
    }

    fn default_alias() -> String {
        gethostname::gethostname()
            .to_string_lossy()
            .trim_end_matches(".local")
            .to_string()
    }
}

/// Everything persisted across restarts.
pub struct Storage {
    pub dir: PathBuf,
    pub destination: PathBuf,
    pub identity: Arc<Identity>,
    pub paired: Paired,
}

impl Storage {
    pub fn load(options: &Options) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&options.config_dir).with_context(|| {
            format!(
                "Could not create config directory {}",
                options.config_dir.display()
            )
        })?;
        // A host-written `alias.txt` takes precedence so settings saved through
        // a native client survive restarts.
        let saved_alias = std::fs::read_to_string(options.config_dir.join("alias.txt"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let alias = saved_alias
            .or_else(|| options.alias.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(Options::default_alias);
        let port = options.port.unwrap_or(53317);
        let destination = match &options.destination {
            Some(path) if !path.as_os_str().is_empty() => path.clone(),
            _ => default_download_dir(),
        };
        std::fs::create_dir_all(&destination).with_context(|| {
            format!("Could not create destination {}", destination.display())
        })?;
        let identity = Arc::new(Identity::load_or_generate(
            &options.config_dir,
            alias,
            port,
            options.device_kind.as_model().to_string(),
            options.device_kind,
        )?);
        let paired = Paired::load(&options.config_dir)?;
        Ok(Self {
            dir: options.config_dir.clone(),
            destination,
            identity,
            paired,
        })
    }
}

fn default_download_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(home) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(home).join("Downloads");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Downloads");
        }
    }
    PathBuf::from(".")
}

/// Self-signed certificate whose SHA-256 fingerprint identifies this device.
pub struct Identity {
    pub alias: String,
    pub port: u16,
    pub device_model: String,
    pub device_kind: DeviceKind,
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

impl Identity {
    pub fn load_or_generate(
        dir: &Path,
        alias: String,
        port: u16,
        device_model: String,
        device_kind: DeviceKind,
    ) -> anyhow::Result<Self> {
        let path = dir.join("identity.pem");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::from_pem(&text, alias, port, device_model, device_kind)
                .with_context(|| format!("Invalid identity file: {}", path.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let identity = Self::generate(alias, port, device_model, device_kind)?;
                identity.save(&path)?;
                Ok(identity)
            }
            Err(err) => Err(err).context(format!("Could not read {}", path.display())),
        }
    }

    fn from_pem(
        text: &str,
        alias: String,
        port: u16,
        device_model: String,
        device_kind: DeviceKind,
    ) -> anyhow::Result<Self> {
        let blocks = pem::parse_many(text)?;
        let cert = blocks
            .iter()
            .find(|b| b.tag() == "CERTIFICATE")
            .context("missing CERTIFICATE block")?;
        let key = blocks
            .iter()
            .find(|b| b.tag().ends_with("PRIVATE KEY"))
            .context("missing PRIVATE KEY block")?;
        let key_pem = pem::encode(key);
        rcgen::KeyPair::from_pem(&key_pem).context("unusable private key")?;
        Ok(Self {
            alias,
            port,
            device_model,
            device_kind,
            fingerprint: fingerprint_from_cert_der(cert.contents()),
            cert_pem: pem::encode(cert),
            key_pem,
        })
    }

    fn save(&self, path: &Path) -> anyhow::Result<()> {
        let contents = format!("{}{}", self.cert_pem, self.key_pem);
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(contents.as_bytes())?;
        }
        #[cfg(not(unix))]
        std::fs::write(path, contents)?;
        Ok(())
    }

    fn generate(
        alias: String,
        port: u16,
        device_model: String,
        device_kind: DeviceKind,
    ) -> anyhow::Result<Self> {
        let cert = localsend::crypto::cert::generate_self_signed()?;
        Ok(Self {
            alias,
            port,
            device_model,
            device_kind,
            fingerprint: cert.fingerprint,
            cert_pem: cert.certificate_pem,
            key_pem: cert.private_key_pem,
        })
    }

    pub fn tls_config(&self) -> TlsConfig {
        TlsConfig {
            cert: self.cert_pem.clone(),
            private_key: self.key_pem.clone(),
        }
    }

    pub fn client_info(&self) -> ClientInfo {
        ClientInfo {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some(self.device_model.clone()),
            device_type: Some(self.device_kind.as_type()),
            token: self.fingerprint.clone(),
        }
    }

    pub fn register_dto(&self) -> RegisterDtoV2 {
        RegisterDtoV2 {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some(self.device_model.clone()),
            device_type: Some(self.device_kind.as_type()),
            fingerprint: self.fingerprint.clone(),
            port: self.port,
            protocol: ProtocolType::Https,
            download: false,
        }
    }

    pub fn multicast_device(&self) -> MulticastDevice {
        MulticastDevice {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some(self.device_model.clone()),
            device_type: Some(self.device_kind.as_type()),
            fingerprint: self.fingerprint.clone(),
            port: self.port,
            protocol: ProtocolType::Https,
            download: false,
        }
    }
}

/// Auto-accept list, persisted as `paired.json`.
#[derive(Default, Serialize, Deserialize)]
struct PairedFile {
    fingerprints: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Paired {
    fingerprints: Arc<Mutex<HashSet<String>>>,
    path: Arc<PathBuf>,
}

impl Paired {
    fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join("paired.json");
        let fingerprints = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<PairedFile>(&text)
                .unwrap_or_default()
                .fingerprints,
            Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err).context(format!("Could not read {}", path.display())),
        };
        Ok(Self {
            fingerprints: Arc::new(Mutex::new(fingerprints.into_iter().collect())),
            path: Arc::new(path),
        })
    }

    pub fn contains(&self, fingerprint: &str) -> bool {
        self.fingerprints
            .lock()
            .map(|set| set.contains(fingerprint))
            .unwrap_or(false)
    }

    pub fn insert(&self, fingerprint: String) {
        let snapshot = match self.fingerprints.lock() {
            Ok(mut set) => {
                set.insert(fingerprint);
                set.iter().cloned().collect()
            }
            Err(_) => return,
        };
        let data = PairedFile {
            fingerprints: snapshot,
        };
        if let Ok(text) = serde_json::to_string_pretty(&data) {
            let _ = std::fs::write(&*self.path, text);
        }
    }
}
