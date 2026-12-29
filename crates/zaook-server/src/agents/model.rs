//! 领域模型与 API DTO。

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentRepo {
    pub id: i64,
    pub name: String,
    pub root: String,
    pub default_branch: String,
    pub worktree_root: String,
    pub gate_command: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Room {
    pub id: i64,
    pub repo_id: i64,
    pub name: String,
    pub branch: String,
    pub base_branch: String,
    pub worktree_path: String,
    pub mode: String,
    pub auto_merge: bool,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomMember {
    pub id: i64,
    pub room_id: i64,
    pub display_name: String,
    pub harness: String,
    pub model: String,
    pub role_prompt: String,
    pub isolated_worktree: Option<String>,
    pub is_leader: bool,
    pub native_session_id: Option<String>,
    pub status: String,
    pub budget_tokens: i64,
    pub used_tokens: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoomMessage {
    pub id: i64,
    pub room_id: i64,
    pub member_id: Option<i64>,
    pub role: String,
    pub content: String,
    pub mentions: Vec<i64>,
    pub parent_message_id: Option<i64>,
    pub parent_task_id: Option<String>,
    pub silent: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomMemory {
    pub id: i64,
    pub room_id: i64,
    pub kind: String,
    pub content: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileLock {
    pub id: i64,
    pub room_id: i64,
    pub member_id: i64,
    pub path_glob: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeJob {
    pub id: i64,
    pub room_id: i64,
    pub repo_id: i64,
    pub branch: String,
    pub status: String,
    pub gate_output: String,
    pub error: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRepoInput {
    pub name: String,
    pub root: String,
    #[serde(default = "default_main")]
    pub default_branch: String,
    #[serde(default)]
    pub worktree_root: String,
    #[serde(default = "default_gate")]
    pub gate_command: String,
}

fn default_main() -> String {
    "main".to_string()
}

fn default_gate() -> String {
    crate::agents::DEFAULT_GATE_COMMAND.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoomInput {
    pub repo_id: i64,
    pub name: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default = "default_main")]
    pub base_branch: String,
    #[serde(default = "default_p2p")]
    pub mode: String,
    #[serde(default = "default_true")]
    pub auto_merge: bool,
}

fn default_p2p() -> String {
    "p2p".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateRoomInput {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub auto_merge: Option<bool>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMemberInput {
    pub display_name: String,
    #[serde(default = "default_agy")]
    pub harness: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub role_prompt: String,
    #[serde(default)]
    pub isolated: bool,
    #[serde(default)]
    pub is_leader: bool,
    #[serde(default)]
    pub budget_tokens: i64,
}

fn default_agy() -> String {
    "agy".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostMessageInput {
    pub content: String,
    #[serde(default)]
    pub parent_message_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimLockInput {
    pub member_id: i64,
    pub path_glob: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMemoryInput {
    pub kind: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomDetail {
    pub room: Room,
    pub repo: AgentRepo,
    pub members: Vec<RoomMember>,
    pub locks: Vec<FileLock>,
    pub memory: Vec<RoomMemory>,
    pub merge_jobs: Vec<MergeJob>,
    pub status: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomListData {
    pub items: Vec<Room>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoListData {
    pub items: Vec<AgentRepo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberListData {
    pub items: Vec<RoomMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageListData {
    pub items: Vec<RoomMessage>,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockListData {
    pub items: Vec<FileLock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryListData {
    pub items: Vec<RoomMemory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeListData {
    pub items: Vec<MergeJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusData {
    pub enabled: bool,
    pub adapters: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnabledData {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomEvent {
    pub room_id: i64,
    pub kind: String,
    pub data: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_enable_auto_merge() {
        let input: CreateRoomInput =
            serde_json::from_str(r#"{"repo_id":1,"name":"demo"}"#).unwrap();
        assert!(input.auto_merge);
        assert_eq!(input.mode, "p2p");
        assert_eq!(input.base_branch, "main");
    }

    #[test]
    fn post_message_defaults_parent() {
        let input: PostMessageInput = serde_json::from_str(r#"{"content":"hello"}"#).unwrap();
        assert_eq!(input.parent_message_id, None);
    }
}
