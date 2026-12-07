use crate::release::connect::{ConnectUploadReceipt, ReleaseBundleManifest};
use crate::release::git::{GitPushReceipt, ReleaseManifest};

#[derive(Clone, Debug)]
pub struct ReleaseResult {
    pub git_manifest: Option<ReleaseManifest>,
    pub git_receipt: Option<GitPushReceipt>,
    pub bundle_manifest: Option<ReleaseBundleManifest>,
    pub upload_receipt: Option<ConnectUploadReceipt>,
    pub succeeded: bool,
    pub failure_stage: Option<String>,
    pub failure_reason: Option<String>,
}
