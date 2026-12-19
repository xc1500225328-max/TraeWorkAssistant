//! MiniMax Code 命令。Tauri 默认转换顶层参数为 camelCase，DTO 保持 snake_case。

mod accounts;
mod checkin;
mod credits;
mod oauth;

pub use accounts::*;
pub use checkin::*;
pub use credits::*;
pub use oauth::*;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| "MiniMax 后台任务异常退出".to_string())?
}
