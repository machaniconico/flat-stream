#![forbid(unsafe_code)]
use super::{parse_unique, Value};
use VulkanLayerManifestError as E;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VulkanLayerManifestError {
    Json,
    Profile,
    LibraryPath,
}
impl std::fmt::Display for E {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Json => "VULKAN_LAYER_INVALID_JSON",
            Self::Profile => "VULKAN_LAYER_INVALID_PROFILE",
            Self::LibraryPath => "VULKAN_LAYER_INVALID_LIBRARY_PATH",
        })
    }
}
impl std::error::Error for E {}

fn component(s: &str) -> bool {
    let name = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = name
        .strip_prefix("COM")
        .or_else(|| name.strip_prefix("LPT"));
    !s.is_empty()&&!s.ends_with([' ','.'])&&!matches!(name.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"CONIN$"|"CONOUT$")&&
 !port.is_some_and(|n|n.chars().count()==1&&"123456789¹²³".contains(n))&&
 !s.chars().any(|c|c.is_control()||r#":/"<>|?*"#.contains(c)||matches!(c as u32,0xad|0x61c|0x180e|0x200b..=0x200f|0x2028..=0x202e|0x2060..=0x206f|0xfeff|0xfff9..=0xfffb|0xfffe|0xffff))
}
fn check(path: &str) -> Result<(), E> {
    if path.len() <= 1024
        && matches!(
            path.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]
        )
        && path[3..].split('\\').all(component)
        && path[3..]
            .rsplit('\\')
            .next()
            .is_some_and(|s| s.len() > 4 && s.to_ascii_lowercase().ends_with(".dll"))
    {
        Ok(())
    } else {
        Err(E::LibraryPath)
    }
}

const PROFILE: &str = r#"{
  "file_format_version": "1.1.0",
  "layer": {
    "name": "VK_LAYER_FLAT_STREAM_capture",
    "type": "GLOBAL",
    "library_path": "",
    "api_version": "1.3.0",
    "implementation_version": "1",
    "description": "Flat Stream game capture",
    "functions": {
      "vkNegotiateLoaderLayerInterfaceVersion": "FlatStreamNegotiateLoaderLayerInterfaceVersion"
    },
    "enable_environment": {
      "FLAT_STREAM_VK_CAPTURE_ENABLE": "1"
    },
    "disable_environment": {
      "FLAT_STREAM_VK_CAPTURE_DISABLE": "1"
    }
  }
}
"#;

pub fn generate_vulkan_layer_manifest(library_path: &str) -> Result<Vec<u8>, E> {
    check(library_path)?;
    Ok(PROFILE
        .replacen("\"\"", &Value::from(library_path).to_string(), 1)
        .into_bytes())
}
pub fn vulkan_layer_library_path(input: &[u8]) -> Result<String, E> {
    if input.len() > 8192 {
        return Err(E::Json);
    }
    let value = parse_unique(input, 8).map_err(|_| E::Json)?;
    let path = value["layer"]["library_path"].as_str().ok_or(E::Profile)?;
    let mut expected: Value = serde_json::from_str(PROFILE).map_err(|_| E::Profile)?;
    expected["layer"]["library_path"] = path.into();
    if expected != value {
        return Err(E::Profile);
    }
    check(path)?;
    Ok(path.into())
}
pub fn validate_vulkan_layer_manifest(input: &[u8]) -> Result<(), E> {
    vulkan_layer_library_path(input).map(drop)
}
