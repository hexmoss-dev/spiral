use async_trait::async_trait;
use spiral_vfs_common::{PromptReply, PromptRequest, RemoteUri};
use spiral_vfs_fuse::{PromptChannel, VfsError, VfsResult};

use crate::queue::SessionQueue;
use crate::session::MtpStorage;

#[async_trait]
pub trait PromptResponder {
    async fn ask(&mut self, request: PromptRequest) -> VfsResult<PromptReply>;
}

#[async_trait]
impl PromptResponder for PromptChannel {
    async fn ask(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        self.prompt(request)
            .await
            .map_err(|err| VfsError::Io(err.to_string()))
    }
}

pub async fn ensure_storages_or_prompt(
    queue: &SessionQueue,
    uri: &RemoteUri,
    prompts: &mut impl PromptResponder,
) -> VfsResult<Vec<MtpStorage>> {
    let mut storages = queue.storages().await?;
    let device_name = queue.device_name().to_owned();
    while storages.is_empty() {
        let request = PromptRequest::DeviceTrust {
            uri: uri.as_str().to_owned(),
            device_name: device_name.clone(),
            message: format!(
                "{device_name} exposes no storage. Unlock the device, choose File Transfer (MTP), and retry."
            ),
        };
        match prompts.ask(request).await? {
            PromptReply::Retry => {
                storages = queue.storages().await?;
            }
            PromptReply::Accept { .. } => {
                // Mount with an empty root if still locked so StoreAdded populates storages live.
                storages = queue.storages().await?;
                break;
            }
            PromptReply::Cancel | PromptReply::Credentials { .. } => {
                return Err(VfsError::Canceled);
            }
        }
    }
    Ok(storages)
}
