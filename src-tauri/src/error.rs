use thiserror::Error;

/// Unified application error serialized safely across the Tauri IPC boundary.
/// Error messages must never contain plaintext secrets, passwords, API keys, or tokens.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("文件系统操作失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("本地数据库操作失败: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("数据序列化失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("TOML 配置解析失败: {0}")]
    Toml(#[from] toml_edit::TomlError),
    #[error("本地密库操作失败: {0}")]
    Vault(String),
    #[error("参数无效: {0}")]
    InvalidInput(String),
    #[error("未找到目标记录: {0}")]
    NotFound(String),
    #[error("内部状态锁异常")]
    LockPoisoned,
}

pub type AppResult<T> = Result<T, AppError>;

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}
