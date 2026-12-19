//! 商汤小浣熊（XiaoRaccoon）命令。Tauri 默认转换顶层参数为 camelCase，DTO 保持 snake_case。

mod accounts;
mod credits;

pub use accounts::*;
pub use credits::*;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| "小浣熊后台任务异常退出".to_string())?
}
