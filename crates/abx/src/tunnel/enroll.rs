#![allow(clippy::similar_names)]

//! hub 节点审批注册表：节点本地密钥登记、管理员 approve/revoke。
//!
//! 注册表保存在 `<data_dir>/hub-nodes.json`（0600）。节点密钥只保存 SHA-256 摘要，
//! 不落盘明文；真实身份校验依赖持有密钥的节点再次发起 `Enroll`。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::system::{RealSystem, System};

/// hub 注册表允许登记的最大节点数（含 pending / approved / revoked）。
pub const MAX_REGISTRY_NODES: usize = 4096;

/// 单条节点记录的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentStatus {
    /// 已申请，等待 hub 管理员批准。
    Pending,
    /// 已批准，可注册并获取网络 token。
    Approved,
    /// 已吊销，拒绝再次加入。
    Revoked,
}

impl EnrollmentStatus {
    /// 用于 CLI 展示的状态文本。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Revoked => "revoked",
        }
    }
}

/// 一条节点注册记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
    /// 节点不可变稳定 uid（旧注册表缺省为空，首次注册时按 `key_hash` 迁移绑定）。
    #[serde(default)]
    pub node_uid: String,
    /// 节点当前显示名 id（同一网络内唯一，可改名）。
    pub node_id: String,
    /// 节点自述说明（旧注册表缺省为空）。
    #[serde(default)]
    pub description: String,
    /// 节点密钥的 SHA-256 hex 摘要。
    pub key_hash: String,
    /// 审批状态。
    pub status: EnrollmentStatus,
    /// 最近一次申请时声明的直连监听端口。
    #[serde(default)]
    pub listen_port: u16,
    /// 最近一次申请时声明的直连公告地址。
    #[serde(default)]
    pub advertise: Option<String>,
    /// 最近一次申请的来源地址（已结合 advertise 推断）。
    #[serde(default)]
    pub last_addr: Option<String>,
    /// 首次申请时间（Unix 秒）。
    pub created_at: u64,
    /// 最近更新时间（Unix 秒）。
    pub updated_at: u64,
}

/// 注册表文件模型。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Registry {
    /// 版本号，便于未来演进。
    #[serde(default = "default_version")]
    pub version: u32,
    /// 节点记录列表。
    #[serde(default)]
    pub nodes: Vec<NodeRecord>,
}

fn default_version() -> u32 {
    1
}

/// 一次 `Enroll` 申请的判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollmentDecision {
    /// 已登记，等待批准。
    Pending,
    /// 已批准，可下发网络 token。
    Approved,
    /// 被拒绝（id 被其他密钥占用 / 已吊销 / 参数非法等）。
    Rejected(String),
}

/// 按 hub 名称从节点根密钥派生独立的申请密钥（同一 node 在不同 hub 使用不同身份，避免跨 hub 关联）。
#[must_use]
pub fn derive_hub_node_key(root_node_key: &str, hub_name: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"abx-hub-node-key-v1\0");
    hasher.update(root_node_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(hub_name.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 计算节点密钥摘要（hex）。
#[must_use]
pub fn key_hash(node_key: &str) -> String {
    let digest = Sha256::digest(node_key.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 校验节点密钥基本格式。
///
/// # Errors
///
/// 密钥为空、过短或包含空白字符时返回错误。
pub fn validate_node_key(node_key: &str) -> Result<()> {
    let trimmed = node_key.trim();
    if trimmed.len() < 32 {
        return Err(anyhow!("节点密钥过短（至少 32 个字符）"));
    }
    if trimmed.len() > 512 {
        return Err(anyhow!("节点密钥过长（最多 512 个字符）"));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || !c.is_ascii_graphic()) {
        return Err(anyhow!("节点密钥包含非法字符"));
    }
    Ok(())
}

/// 校验节点 id 基本格式。
///
/// # Errors
///
/// id 为空、过长或包含非 `[A-Za-z0-9._-]` 字符时返回错误。
pub fn validate_node_id(node_id: &str) -> Result<()> {
    if node_id.trim().is_empty() {
        return Err(anyhow!("node_id 不能为空"));
    }
    if node_id.len() > 128 {
        return Err(anyhow!("node_id 过长（最多 128 个字符）"));
    }
    if !node_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err(anyhow!("node_id 仅允许字母、数字与 `-_.`"));
    }
    Ok(())
}

/// 校验节点 uid 基本格式。
///
/// # Errors
///
/// uid 为空、过长或包含非法字符时返回错误。
pub fn validate_node_uid(node_uid: &str) -> Result<()> {
    if node_uid.trim().is_empty() {
        return Err(anyhow!("node_uid 不能为空（请重新运行 `abx init` 生成节点 uid）"));
    }
    if !abx_core::config::is_valid_node_uid(node_uid) {
        return Err(anyhow!("node_uid 仅允许字母、数字与 `-_.`（最多 64 个字符）"));
    }
    Ok(())
}

fn record_matches_identity(record: &NodeRecord, identity: &str) -> bool {
    (!record.node_uid.is_empty() && record.node_uid == identity) || record.node_id == identity
}

fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 加载注册表；文件不存在时返回空注册表。
///
/// # Errors
///
/// 读取失败或 JSON 解析失败时返回错误。
pub fn load(path: &Path) -> Result<Registry> {
    let system = RealSystem;
    let Some(text) = system.read_to_string(path)? else {
        return Ok(Registry { version: 1, nodes: Vec::new() });
    };
    if text.trim().is_empty() {
        return Ok(Registry { version: 1, nodes: Vec::new() });
    }
    let mut registry: Registry = serde_json::from_str(&text)
        .with_context(|| format!("解析节点注册表失败: {}", path.display()))?;
    if registry.version == 0 {
        registry.version = 1;
    }
    Ok(registry)
}

fn save_locked(path: &Path, registry: &Registry) -> Result<()> {
    let text = serde_json::to_string_pretty(registry)?;
    RealSystem.write_file(path, &format!("{text}\n"), 0o600)
}

/// 在文件锁保护下读取并修改注册表，然后原子写回。
fn mutate<T>(path: &Path, update: impl FnOnce(&mut Registry) -> Result<T>) -> Result<T> {
    let _guard = crate::lock::acquire_lock(path, "节点注册表")?;
    let mut registry = load(path)?;
    let out = update(&mut registry)?;
    save_locked(path, &registry)?;
    Ok(out)
}

/// 旧注册表（无 uid）按 `key_hash` 找回记录；若多条测试/异常记录共享同一摘要，
/// 优先匹配同名 `node_id`，仍无法唯一确定时视为未匹配，避免把别人的记录改绑。
fn legacy_record_index(registry: &Registry, hash: &str, node_id: &str) -> Option<usize> {
    let matches: Vec<usize> = registry
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, r)| r.node_uid.is_empty() && r.key_hash == hash)
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [only] => Some(*only),
        _ => matches.iter().copied().find(|i| registry.nodes[*i].node_id == node_id),
    }
}

/// 记录一次节点加入申请并返回判定结果。
///
/// `node_uid` 是不可变身份；`node_id` 是当前显示名。同 uid 的新密钥会被拒绝；
/// 同 uid + 同 key 可重复申请（Pending/Approved 均幂等刷新地址与显示名）；
/// 同一网络内显示名不能与其他节点重复。
///
/// # Errors
///
/// 参数非法或注册表读写失败时返回错误。
#[expect(
    clippy::too_many_arguments,
    reason = "注册申请字段来自线协议，集中传入比临时 struct 更直接"
)]
pub fn submit_enrollment(
    path: &Path,
    node_uid: &str,
    node_id: &str,
    node_key: &str,
    listen_port: u16,
    advertise: Option<&str>,
    peer: &str,
    description: &str,
) -> Result<EnrollmentDecision> {
    validate_node_uid(node_uid)?;
    validate_node_id(node_id)?;
    let description =
        abx_core::config::validate_node_description(description).map_err(|err| anyhow!(err))?;
    validate_node_key(node_key)?;
    if listen_port == 0 {
        return Err(anyhow!("listen_port 不能为 0"));
    }
    let hash = key_hash(node_key);
    let addr = advertise
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| Some(format!("{peer}:{listen_port}")));
    let now = unix_secs();
    mutate(path, |registry| {
        // 先按 uid 查找；旧注册表没有 uid 时按 key_hash 找回原记录并补绑 uid。
        let existing_index = registry
            .nodes
            .iter()
            .position(|r| r.node_uid.is_empty() && r.node_id == node_id && r.key_hash == hash)
            .or_else(|| registry.nodes.iter().position(|r| r.node_uid == node_uid))
            .or_else(|| legacy_record_index(registry, &hash, node_id));
        if let Some(index) = existing_index {
            if registry.nodes[index].key_hash != hash {
                return Ok(EnrollmentDecision::Rejected(format!(
                    "节点 uid `{node_uid}` 已被其他节点密钥占用，请重新初始化生成新密钥"
                )));
            }
            if registry.nodes[index].status == EnrollmentStatus::Revoked {
                return Ok(EnrollmentDecision::Rejected(format!(
                    "节点 `{node_id}`（{node_uid}）已被 hub 吊销，拒绝加入"
                )));
            }
            if let Some(other) = registry
                .nodes
                .iter()
                .enumerate()
                .find(|(i, r)| *i != index && r.node_id == node_id)
                .map(|(_, r)| r)
            {
                return Ok(EnrollmentDecision::Rejected(format!(
                    "节点名 `{node_id}` 已被节点 {} 占用，请为当前节点换一个名称",
                    other.node_uid
                )));
            }
            let record = &mut registry.nodes[index];
            record.node_uid = node_uid.to_string();
            record.node_id = node_id.to_string();
            record.description.clone_from(&description);
            record.listen_port = listen_port;
            record.advertise = advertise.filter(|s| !s.trim().is_empty()).map(ToOwned::to_owned);
            record.last_addr = addr;
            record.updated_at = now;
            return Ok(match record.status {
                EnrollmentStatus::Pending => EnrollmentDecision::Pending,
                EnrollmentStatus::Approved => EnrollmentDecision::Approved,
                EnrollmentStatus::Revoked => unreachable!("revoked 已在上面拒绝"),
            });
        }
        if let Some(existing) = registry.nodes.iter().find(|r| r.key_hash == hash) {
            return Ok(EnrollmentDecision::Rejected(match existing.status {
                EnrollmentStatus::Revoked => "该节点密钥已被 hub 吊销，拒绝重新加入".to_string(),
                _ => format!(
                    "该节点密钥已绑定到节点 `{}`（{}），请恢复原 uid 或重新初始化生成新密钥",
                    existing.node_id, existing.node_uid
                ),
            }));
        }
        if let Some(existing) = registry.nodes.iter().find(|r| r.node_id == node_id) {
            return Ok(EnrollmentDecision::Rejected(format!(
                "节点名 `{node_id}` 已被节点 {} 占用，请为当前节点换一个名称",
                existing.node_uid
            )));
        }
        if registry.nodes.len() >= MAX_REGISTRY_NODES {
            return Ok(EnrollmentDecision::Rejected(format!(
                "hub 节点登记数量已达上限（{MAX_REGISTRY_NODES}），请联系 hub 管理员清理或吊销旧节点"
            )));
        }
        registry.nodes.push(NodeRecord {
            node_uid: node_uid.to_string(),
            node_id: node_id.to_string(),
            description,
            key_hash: hash,
            status: EnrollmentStatus::Pending,
            listen_port,
            advertise: advertise.filter(|s| !s.trim().is_empty()).map(ToOwned::to_owned),
            last_addr: addr,
            created_at: now,
            updated_at: now,
        });
        Ok(EnrollmentDecision::Pending)
    })
}

/// 注册时校验身份、迁移旧记录 uid，并允许节点只改显示名（名称仍须网络内唯一）。
///
/// # Errors
///
/// 未登记、未批准、密钥不匹配、名称被占用或注册表读写失败时返回错误文本。
pub fn register_node(
    path: &Path,
    node_uid: &str,
    node_id: &str,
    node_key: &str,
    description: &str,
) -> Result<()> {
    validate_node_uid(node_uid)?;
    validate_node_id(node_id)?;
    let description =
        abx_core::config::validate_node_description(description).map_err(|err| anyhow!(err))?;
    validate_node_key(node_key)?;
    let hash = key_hash(node_key);
    let now = unix_secs();
    mutate(path, |registry| {
        let index = registry
            .nodes
            .iter()
            .position(|r| r.node_uid.is_empty() && r.node_id == node_id && r.key_hash == hash)
            .or_else(|| {
                registry.nodes.iter().position(|r| !r.node_uid.is_empty() && r.node_uid == node_uid)
            })
            .or_else(|| legacy_record_index(registry, &hash, node_id))
            .ok_or_else(|| {
                anyhow!(
                    "节点 `{node_id}`（{node_uid}）未在 hub 登记，请先发起加入申请并执行 `abx hub approve {node_id}`"
                )
            })?;
        match registry.nodes[index].status {
            EnrollmentStatus::Approved => {}
            EnrollmentStatus::Pending => {
                return Err(anyhow!("节点 `{node_id}` 尚未获得 hub 管理员批准"));
            }
            EnrollmentStatus::Revoked => {
                return Err(anyhow!("节点 `{node_id}` 已被 hub 吊销"));
            }
        }
        if registry.nodes[index].key_hash != hash {
            return Err(anyhow!("节点 `{node_id}` 身份密钥校验失败"));
        }
        if let Some(other) = registry
            .nodes
            .iter()
            .enumerate()
            .find(|(i, r)| *i != index && r.node_id == node_id)
            .map(|(_, r)| r)
        {
            return Err(anyhow!(
                "节点名 `{node_id}` 已被节点 {} 占用，请修改本节点 [node].id 后重试",
                other.node_uid
            ));
        }
        let record = &mut registry.nodes[index];
        let changed = record.node_uid != node_uid
            || record.node_id != node_id
            || record.description != description;
        record.node_uid = node_uid.to_string();
        record.node_id = node_id.to_string();
        record.description.clone_from(&description);
        if changed {
            record.updated_at = now;
        }
        Ok(())
    })
}

/// 检查节点的注册权限：只有 hub 管理员已批准（approved）的节点才允许注册。
///
/// # Errors
///
/// 注册表读取失败时返回错误。
pub fn registration_allowed(path: &Path, identity: &str) -> Result<Result<(), String>> {
    let registry = load(path)?;
    let Some(record) = registry.nodes.iter().find(|r| record_matches_identity(r, identity)) else {
        return Ok(Err(format!(
            "节点 `{identity}` 未在 hub 登记，请先发起加入申请并执行 `abx hub approve {identity}`"
        )));
    };
    match record.status {
        EnrollmentStatus::Approved => Ok(Ok(())),
        EnrollmentStatus::Pending => {
            Ok(Err(format!("节点 `{}` 尚未获得 hub 管理员批准", record.node_id)))
        }
        EnrollmentStatus::Revoked => Ok(Err(format!("节点 `{}` 已被 hub 吊销", record.node_id))),
    }
}

/// 检查节点是否已批准，并校验其按 hub 派生的 `node_key` 与登记摘要一致。
///
/// 用于 `Register` / `Authorize` / `ListChrome`：共享 token 相同的前提下，
/// 仍必须证明自己持有对应节点的身份密钥，避免其他已批准节点冒充。
///
/// # Errors
///
/// 注册表读取失败时返回错误；校验失败通过内层 `Err` 返回。
pub fn registration_allowed_with_key(
    path: &Path,
    identity: &str,
    node_key: &str,
) -> Result<Result<(), String>> {
    let registry = load(path)?;
    let Some(record) = registry.nodes.iter().find(|r| record_matches_identity(r, identity)) else {
        return Ok(Err(format!(
            "节点 `{identity}` 未在 hub 登记，请先发起加入申请并执行 `abx hub approve {identity}`"
        )));
    };
    match record.status {
        EnrollmentStatus::Approved => {}
        EnrollmentStatus::Pending => {
            return Ok(Err(format!("节点 `{}` 尚未获得 hub 管理员批准", record.node_id)));
        }
        EnrollmentStatus::Revoked => {
            return Ok(Err(format!("节点 `{}` 已被 hub 吊销", record.node_id)));
        }
    }
    if node_key.trim().is_empty() {
        return Ok(Err(format!("节点 `{}` 缺少身份密钥 node_key", record.node_id)));
    }
    if record.key_hash != key_hash(node_key.trim()) {
        return Ok(Err(format!("节点 `{}` 身份密钥校验失败", record.node_id)));
    }
    Ok(Ok(()))
}

/// 读取已批准节点登记的身份密钥摘要，供 allowlist grant 来源绑定。
///
/// # Errors
///
/// 注册表读取失败时返回错误；未登记或未批准时返回 `Ok(None)`。
pub fn approved_key_hash(path: &Path, identity: &str) -> Result<Option<String>> {
    let registry = load(path)?;
    Ok(registry
        .nodes
        .iter()
        .find(|r| record_matches_identity(r, identity) && r.status == EnrollmentStatus::Approved)
        .map(|r| r.key_hash.clone()))
}

/// 返回已批准节点的当前显示名；未登记/未批准时返回 None。
///
/// # Errors
///
/// 注册表读写失败时返回错误。
pub fn approved_display_name(path: &Path, identity: &str) -> Result<Option<String>> {
    let registry = load(path)?;
    Ok(registry
        .nodes
        .iter()
        .find(|r| record_matches_identity(r, identity) && r.status == EnrollmentStatus::Approved)
        .map(|r| r.node_id.clone()))
}

/// 批准一个待审批节点（也支持重新批准已吊销节点）。`selector` 可为 uid 或当前显示名。
///
/// # Errors
///
/// 节点不存在或注册表读写失败时返回错误。
pub fn approve_node(path: &Path, selector: &str) -> Result<EnrollmentStatus> {
    let now = unix_secs();
    mutate(path, |registry| {
        let record = registry
            .nodes
            .iter_mut()
            .find(|r| record_matches_identity(r, selector))
            .ok_or_else(|| anyhow!("未找到等待审批的节点 `{selector}`"))?;
        let previous = record.status;
        record.status = EnrollmentStatus::Approved;
        record.updated_at = now;
        Ok(previous)
    })
}

/// 吊销一个节点；吊销后该节点无法再注册或重新加入。`selector` 可为 uid 或当前显示名。
///
/// # Errors
///
/// 节点不存在或注册表读写失败时返回错误。
pub fn revoke_node(path: &Path, selector: &str) -> Result<EnrollmentStatus> {
    let now = unix_secs();
    mutate(path, |registry| {
        let record = registry
            .nodes
            .iter_mut()
            .find(|r| record_matches_identity(r, selector))
            .ok_or_else(|| anyhow!("未找到节点 `{selector}`"))?;
        let previous = record.status;
        record.status = EnrollmentStatus::Revoked;
        record.updated_at = now;
        Ok(previous)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_by_uid_keeps_approval_and_key_but_rejects_display_name_collision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub-nodes.json");
        let key = "a".repeat(64);
        assert_eq!(
            submit_enrollment(&path, "u-mac-1", "mac-1", &key, 7940, None, "10.0.0.5:5000", "")
                .unwrap(),
            EnrollmentDecision::Pending
        );
        approve_node(&path, "u-mac-1").unwrap();
        register_node(&path, "u-mac-1", "mac-renamed", &key, "").unwrap();
        let registry = load(&path).unwrap();
        let record = registry.nodes.iter().find(|r| r.node_uid == "u-mac-1").unwrap();
        assert_eq!(record.node_id, "mac-renamed");
        assert_eq!(record.status, EnrollmentStatus::Approved);
        assert_eq!(record.key_hash, key_hash(&key));
        assert!(registration_allowed_with_key(&path, "u-mac-1", &key).unwrap().is_ok());

        let other_key = "b".repeat(64);
        submit_enrollment(&path, "u-mac-2", "mac-2", &other_key, 7940, None, "10.0.0.6:5000", "")
            .unwrap();
        let err = register_node(&path, "u-mac-1", "mac-2", &key, "").unwrap_err();
        assert!(format!("{err:#}").contains("已被节点"), "{err:#}");
    }

    #[test]
    fn enrollment_requires_approval_and_preserves_key_binding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub-nodes.json");
        let key = "a".repeat(64);

        let first =
            submit_enrollment(&path, "u-mac-1", "mac-1", &key, 7940, None, "10.0.0.5:5000", "")
                .unwrap();
        assert_eq!(first, EnrollmentDecision::Pending);

        let other_key = "b".repeat(64);
        let conflict = submit_enrollment(
            &path,
            "u-mac-1",
            "mac-1",
            &other_key,
            7940,
            None,
            "10.0.0.9:5000",
            "",
        )
        .unwrap();
        assert!(matches!(conflict, EnrollmentDecision::Rejected(_)));

        assert_eq!(approve_node(&path, "mac-1").unwrap(), EnrollmentStatus::Pending);
        let approved =
            submit_enrollment(&path, "u-mac-1", "mac-1", &key, 7940, None, "10.0.0.5:5000", "")
                .unwrap();
        assert_eq!(approved, EnrollmentDecision::Approved);
        assert!(registration_allowed(&path, "mac-1").unwrap().is_ok());
        assert!(registration_allowed_with_key(&path, "mac-1", &key).unwrap().is_ok());
        assert!(registration_allowed_with_key(&path, "mac-1", &other_key).unwrap().is_err());
        assert!(registration_allowed_with_key(&path, "mac-1", "").unwrap().is_err());

        assert_eq!(revoke_node(&path, "mac-1").unwrap(), EnrollmentStatus::Approved);
        assert!(registration_allowed(&path, "mac-1").unwrap().is_err());
        let revoked =
            submit_enrollment(&path, "u-mac-1", "mac-1", &key, 7940, None, "10.0.0.5:5000", "")
                .unwrap();
        assert!(matches!(revoked, EnrollmentDecision::Rejected(_)));

        let registry = load(&path).unwrap();
        assert_eq!(registry.nodes.len(), 1);
        assert_ne!(registry.nodes[0].key_hash, key, "注册表不应保存明文密钥");
    }

    #[test]
    fn enrollment_persists_and_updates_trimmed_description() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub-nodes.json");
        let key = "a".repeat(64);

        assert_eq!(
            submit_enrollment(
                &path,
                "u-mac-1",
                "mac-1",
                &key,
                7940,
                None,
                "10.0.0.5:5000",
                "  Mac 工作机：Figma  ",
            )
            .unwrap(),
            EnrollmentDecision::Pending
        );
        approve_node(&path, "u-mac-1").unwrap();
        let record = load(&path).unwrap().nodes[0].clone();
        assert_eq!(record.description, "Mac 工作机：Figma");

        register_node(&path, "u-mac-1", "mac-1", &key, "Mac：Figma / Slack").unwrap();
        let record = load(&path).unwrap().nodes[0].clone();
        assert_eq!(record.description, "Mac：Figma / Slack");

        // 空说明是合法值：允许显式清空。
        register_node(&path, "u-mac-1", "mac-1", &key, "").unwrap();
        assert_eq!(load(&path).unwrap().nodes[0].description, "");

        let err = register_node(&path, "u-mac-1", "mac-1", &key, "line1\nline2").unwrap_err();
        assert!(format!("{err:#}").contains("控制字符"), "{err:#}");
    }

    #[test]
    fn enrollment_rejects_when_registry_reaches_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub-nodes.json");
        let nodes: Vec<NodeRecord> = (0..MAX_REGISTRY_NODES)
            .map(|index| NodeRecord {
                node_uid: format!("u-node-{index}"),
                node_id: format!("node-{index}"),
                description: String::new(),
                key_hash: format!("hash-{index}"),
                status: EnrollmentStatus::Pending,
                listen_port: 7940,
                advertise: None,
                last_addr: None,
                created_at: 0,
                updated_at: 0,
            })
            .collect();
        let registry = Registry { version: 1, nodes };
        std::fs::write(&path, serde_json::to_string(&registry).unwrap()).unwrap();
        let key = "k".repeat(64);
        let decision =
            submit_enrollment(&path, "u-extra", "extra", &key, 7940, None, "127.0.0.1:1", "")
                .unwrap();
        assert!(
            matches!(&decision, EnrollmentDecision::Rejected(message) if message.contains("上限")),
            "{decision:?}"
        );
    }

    #[test]
    fn validate_node_id_and_key_formats() {
        assert!(validate_node_id("mac-1.local").is_ok());
        assert!(validate_node_id("bad id").is_err());
        assert!(validate_node_key(&"f".repeat(64)).is_ok());
        assert!(validate_node_key("short").is_err());
    }
}
