use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Bundled,
    #[serde(alias = "external_provider")]
    User,
    ResourcePack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Resource,
    Measurement,
    ImageFilter,
    ImageReader,
    ImageWriter,
    Exporter,
    ImageTransform,
}

// Ignore only the retired v1 marker, including in handshakes with older binaries.
// Keep rejecting unknown capabilities and never emit the marker in new packages.
pub(crate) fn read_capabilities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Capability>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .into_iter()
        .filter(|name| name != "runtime_provider")
        .map(|name| Capability::deserialize(serde::de::value::StringDeserializer::new(name)))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Gray8,
    Gray16,
    GrayAlpha8,
    GrayAlpha16,
    Rgba8,
    Rgba16,
}

impl PixelFormat {
    pub fn channels(self) -> usize {
        match self {
            Self::Gray8 | Self::Gray16 => 1,
            Self::GrayAlpha8 | Self::GrayAlpha16 => 2,
            Self::Rgba8 | Self::Rgba16 => 4,
        }
    }

    pub fn bytes_per_channel(self) -> usize {
        match self {
            Self::Gray8 | Self::GrayAlpha8 | Self::Rgba8 => 1,
            Self::Gray16 | Self::GrayAlpha16 | Self::Rgba16 => 2,
        }
    }

    pub fn depth_bits(self) -> u8 {
        (self.bytes_per_channel() * 8) as u8
    }

    pub fn expected_byte_len(self, width: u32, height: u32) -> Option<u64> {
        let pixels = u64::from(width).checked_mul(u64::from(height))?;
        pixels
            .checked_mul(self.channels() as u64)?
            .checked_mul(self.bytes_per_channel() as u64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Table,
    Frame,
    Artifact,
    Resource,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ParamKind {
    Number {
        min: f64,
        max: f64,
        default: f64,
        #[serde(default)]
        step: Option<f64>,
        #[serde(default)]
        unit: String,
    },
    Bool {
        default: bool,
    },
    Enum {
        options: Vec<String>,
        default: usize,
    },
    String {
        #[serde(default)]
        default: String,
        #[serde(default)]
        max_len: Option<usize>,
    },
}

impl ParamKind {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Number {
                min,
                max,
                default,
                step,
                ..
            } => {
                min.is_finite()
                    && max.is_finite()
                    && default.is_finite()
                    && min <= max
                    && (*min..=*max).contains(default)
                    && step.is_none_or(|s| s.is_finite() && s > 0.0)
            }
            Self::Bool { .. } => true,
            Self::Enum { options, default } => !options.is_empty() && *default < options.len(),
            Self::String { default, max_len } => {
                max_len.is_none_or(|limit| default.chars().count() <= limit)
            }
        }
    }

    pub fn default_value(&self) -> Value {
        match self {
            Self::Number { default, .. } => Value::from(*default),
            Self::Bool { default } => Value::from(*default),
            Self::Enum { options, default } => options
                .get(*default)
                .cloned()
                .map(Value::String)
                .unwrap_or(Value::Null),
            Self::String { default, .. } => Value::String(default.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub key: String,
    pub label: String,
    pub kind: ParamKind,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
    pub group: String,
    #[serde(default)]
    pub description: String,
    pub capability: Capability,
    #[serde(default)]
    pub input_formats: Vec<PixelFormat>,
    pub output_kind: OutputKind,
    #[serde(default)]
    pub supports_roi: bool,
    #[serde(default)]
    pub supports_preview: bool,
    #[serde(default)]
    pub params: Vec<ParamSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceEntry {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol_major: u16,
    pub delivery: Delivery,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub license: String,
    #[serde(default, deserialize_with = "crate::manifest::read_capabilities")]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub permissions: String,
    #[serde(default)]
    pub limitations: String,
    #[serde(default)]
    pub entrypoint: Option<String>,
    /// The plugin entrypoint accepts --manage to show its own independent UI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_manager: bool,
    #[serde(default)]
    pub supported_extensions: Vec<String>,
    #[serde(default)]
    pub resources: Vec<ResourceEntry>,
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    /// Optional presentation hints, never permission to execute a command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributes: Vec<Contribution>,
}
impl PackageManifest {
    /// Visible command name. Stable identifiers are kept for execution and provenance.
    pub fn command_label<'a>(&'a self, cmd: &'a CommandSpec) -> &'a str {
        self.contributes
            .iter()
            .find(|h| h.command == cmd.id && !h.title.trim().is_empty())
            .map_or(&cmd.title, |h| &h.title)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contribution {
    pub command: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub locations: Vec<String>,
    #[serde(default)]
    pub order: i16,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Parameter key -> wire value -> localized display text. Never used as a wire value.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub option_labels:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}
