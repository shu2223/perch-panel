//! An image ID can refer to a multi-platform index. Only the selected
//! container manifest (or an unambiguous single image) establishes the platform.
use super::*;
use bollard::models::{ImageInspect, OciPlatform};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Platform {
    #[serde(rename = "linux/amd64")]
    Amd64,
    #[serde(rename = "linux/arm64")]
    Arm64,
}

const UNKNOWN: &str =
    "无法核对模板镜像的平台。请在使用标准 Linux amd64 或 arm64 镜像的主机上检查 Docker。";

impl Platform {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Amd64 => "linux/amd64",
            Self::Arm64 => "linux/arm64",
        }
    }
    pub(crate) fn native(self) -> bool {
        matches!(
            (self, std::env::consts::ARCH),
            (Self::Amd64, "x86_64") | (Self::Arm64, "aarch64")
        )
    }
    fn parse(os: Option<&str>, arch: Option<&str>, variant: Option<&str>) -> Result<Self, String> {
        match (os, arch, variant.unwrap_or_default()) {
            (Some("linux"), Some("amd64"), "" | "v1") => Ok(Self::Amd64),
            (Some("linux"), Some("arm64"), "" | "v8") => Ok(Self::Arm64),
            _ => Err(UNKNOWN.into()),
        }
    }
    fn selected(selected: OciPlatform) -> Result<Self, String> {
        Self::parse(
            selected.os.as_deref(),
            selected.architecture.as_deref(),
            selected.variant.as_deref(),
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LocalImage {
    pub id: String,
    pub platform: Platform,
}
impl LocalImage {
    fn parse(data: ImageInspect) -> Result<Self, String> {
        Ok(Self {
            id: data.id.filter(|id| valid_image_id(id)).ok_or(UNKNOWN)?,
            platform: Platform::parse(
                data.os.as_deref(),
                data.architecture.as_deref(),
                data.variant.as_deref(),
            )?,
        })
    }
}

impl Engine {
    pub(crate) async fn local_image(&self, name: &str) -> Result<LocalImage, String> {
        LocalImage::parse(self.image_details(name).await?)
    }
    pub(crate) async fn container_platform(
        &self,
        id: &str,
        expected: &str,
    ) -> Result<Platform, String> {
        validate_id(id)?;
        if !valid_image_id(expected) {
            return Err(UNKNOWN.into());
        }
        let data = bounded(10, async {
            self.0.inspect_container(id, None).await.map_err(explain)
        })
        .await?;
        if data.id.as_deref() != Some(id) || data.image.as_deref() != Some(expected) {
            return Err("容器镜像发生变化，请重新检查。".into());
        }
        if let Some(selected) = data.image_manifest_descriptor.and_then(|d| d.platform) {
            return Platform::selected(selected);
        }
        // Older Docker data stores report only a single image. Never use
        // the host's default choice to infer a source platform from an index.
        let image = self.image_details(expected).await?;
        if image
            .descriptor
            .as_ref()
            .and_then(|d| d.media_type.as_deref())
            .is_some_and(|s| s.contains("index") || s.contains("manifest.list"))
            || image.id.as_deref() != Some(expected)
        {
            return Err(UNKNOWN.into());
        }
        Ok(LocalImage::parse(image)?.platform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_platform_and_valid_id_are_both_required() {
        let fixture = |arch: &str, variant: &str| ImageInspect {
            os: Some("linux".into()),
            id: Some(format!("sha256:{}", "0".repeat(64))),
            architecture: Some(arch.into()),
            variant: Some(variant.into()),
            ..Default::default()
        };
        let arm = LocalImage::parse(fixture("arm64", "v8")).unwrap();
        let amd = LocalImage::parse(fixture("amd64", "")).unwrap();
        assert_eq!(arm.id, amd.id);
        assert_ne!(arm, amd);
        assert_eq!(arm.platform.name(), "linux/arm64");
        for (arch, variant) in [("arm", "v7"), ("amd64", "v3"), ("arm64", "v9"), ("", "")] {
            assert!(LocalImage::parse(fixture(arch, variant)).is_err());
        }
        let mut other = fixture("arm64", "v8");
        other.os = Some("windows".into());
        assert!(LocalImage::parse(other).is_err());
        assert!(Platform::selected(OciPlatform::default()).is_err());
    }
}
