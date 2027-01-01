//! 本地数据目录与缓存路径管理（%LOCALAPPDATA%\ShelfClip\）

use crate::error::AppError;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// 应用本地目录结构
#[derive(Debug, Clone, Serialize)]
pub struct AppPaths {
    pub root_dir: PathBuf,
    pub db_path: PathBuf,
    pub images_dir: PathBuf,
    pub thumbs_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl AppPaths {
    /// 基于指定根目录构建路径结构（方便单元测试使用隔离临时目录）
    pub fn from_root(root_dir: impl AsRef<Path>) -> Self {
        let root = root_dir.as_ref().to_path_buf();
        let cache_dir = root.join("cache");
        Self {
            db_path: root.join("data.db"),
            images_dir: cache_dir.join("images"),
            thumbs_dir: cache_dir.join("thumbs"),
            logs_dir: root.join("logs"),
            root_dir: root,
        }
    }

    /// 解析默认的 %LOCALAPPDATA%\ShelfClip\ 目录
    pub fn resolve_default() -> Result<Self, AppError> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| AppError::PathResolve("环境变量 LOCALAPPDATA 未设置".to_string()))?;
        Ok(Self::from_root(PathBuf::from(local_app_data).join("ShelfClip")))
    }

    /// 确保全部必需目录已创建
    pub fn ensure_all_dirs(&self) -> Result<(), AppError> {
        std::fs::create_dir_all(&self.root_dir)?;
        std::fs::create_dir_all(&self.images_dir)?;
        std::fs::create_dir_all(&self.thumbs_dir)?;
        std::fs::create_dir_all(&self.logs_dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_layout_and_creation() {
        let unique = format!(
            "shelfclip_paths_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_root = std::env::temp_dir().join(unique);
        let paths = AppPaths::from_root(&temp_root);

        assert!(paths.ensure_all_dirs().is_ok());
        assert!(paths.root_dir.is_dir());
        assert!(paths.images_dir.is_dir());
        assert!(paths.thumbs_dir.is_dir());
        assert!(paths.logs_dir.is_dir());
        assert_eq!(paths.db_path, temp_root.join("data.db"));

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
