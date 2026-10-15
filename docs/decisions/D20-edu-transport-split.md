# D20: edu 传输层可插拔（可行性验证）

> 决策编号: D20
> 日期: 2026-10-10
> 状态: **可行性已验证，待决策**（本文只给数据与方案，不含已实施的代码改动）
> 关联: D19（企微长连接，已实施）· `docs/edu-p2p-design.md` · `docs/doc-code-audit-report.md`

---

## 〇、先看结论

| 问题 | 答案 |
|---|---|
| 能做成现有 `src/plugin/`（WASM/Extism）插件吗？ | ❌ **不能** —— 沙盒物理上跑不了 iroh（32 MiB / 30s / 无 WS / 无异步常驻 / 无 SQLite） |
| 进程外 sidecar（复用 `src/mcp/` 三传输）可行吗？ | 🟡 可行，但**不划算** —— 它是 feature 门控的"运行时版本"，多背一层 IPC |
| 只把 P2P 传输层做成可插拔后端？ | ✅ **可行性高** —— 生产代码只需改 **2 处** |
| 有阻塞项吗？ | **1 个**：`allowlist.rs` / `authz.rs` 用的 `iroh::{PublicKey, SecretKey, Signature}` 实为 iroh **重导出的 ed25519-dalek**，门控 iroh 前必须把 `ed25519-dalek` 提为直接依赖 |

**净结论**：edu 已经是"插件"了，只是以库的形式内嵌。把它变成插件的唯一实际收益是让 `rhermes.exe` 不链接 iroh —— 而这件事用 Cargo feature 门控就能拿到，**不需要任何 IPC**。

---

## 一、实测数据

全部来自 `cargo metadata` + `rg` 式源码检索，不是估算。

| 指标 | 值 |
|---|---|
| 依赖图唯一 crate | 865（直接依赖 51） |
| **仅由 iroh 三件套引入的 crate** | **184（占 21%）** |
| iroh 独有 rlib 体积 | 323.9 MB / 全依赖 2122.7 MB = 15.3% |
| 三个 release exe | **均 72.8 MB**（内容完全一致，都含 edu + iroh） |
| `src/edu/` | 25 文件 / 13,293 行 |
| 其中**零 iroh 引用**的文件 | 13 个 / **约 6,000 行**（store 2224 · registrar 685 · teacher 663 · setup 426 · reflection 399 · course 377 · auth 210 · dashboard 206 · mod 989 · e2e_tests 221） |
| `EndpointId` 使用 | 102 处 / 14 文件 |
| `SectionKey` 使用 | 78 处 / 10 文件（含 `agent/router.rs` 8 处） |
| `SectionKey` 字段访问 | `.section_id` 33 · `.teacher` 24 |

### edu 的真实分层

| 层 | 文件 | 行数 | iroh 耦合 |
|---|---|---|---|
| ① 教学核心 | store / registrar / teacher / setup / reflection / course / auth / dashboard / mod | ~6,000 | **零**（这批文件连 `use super::` 都没有，纯 CLI + SQLite） |
| ② 传输编排 | `host.rs`(744) `serve.rs`(628) `model.rs`(228) | ~1,600 | **极薄**（生产代码仅 2 处） |
| ③ iroh 传输 | `runtime.rs`(1041) `net/`(821) `allowlist.rs`(804) `p2p.rs`(761) `gossip.rs`(400) `authz.rs`(355) `client_app.rs`(433) `identity.rs`(299) `blobs.rs`(179) | ~5,100 | 重度 |

> `allowlist.rs` / `authz.rs` 虽在逻辑上属"授权"，但因 `use iroh_gossip::{Gossip, GossipReceiver}` 与 `impl EndpointHooks`，**必须留在第 ③ 层**。

---

## 二、耦合面清单（决定工作量的关键）

### 2.1 生产代码硬耦合：**2 处** ✅

```rust
// src/edu/model.rs:122-133
pub struct SectionKey {
    pub teacher: iroh::EndpointId,     // ← 第 1 处：字段类型
    pub section_id: i64,
}
impl SectionKey {
    pub fn new(teacher: iroh::EndpointId, section_id: i64) -> Self {   // ← 第 2 处：构造器
```

全项目 `EndpointId` 有 102 处，但其余 100 处都在第 ③ 层内部（本就随 feature 一起消失）。

### 2.2 为什么 `EndpointId` 能这么容易抽走

实测 `SectionKey.teacher` 上**真正执行的操作只有 3 种**：

| 操作 | 处数 |
|---|---|
| `to_string()` / `trim()` | 3 |
| 相等比较（`==`） | 若干 |
| `PublicKey::from_str(&self.teacher)`（allowlist 校验签名，**用的是字符串 hex**） | 1 |

**没有**任何一处拿它去做网络操作。真正连网的地方（`endpoint.connect(peer, addr)`、`EndpointAddr`、`gossip::topic`）都在第 ③ 层内部，且已在 `SectionSession` / `TeacherRuntime` 之后。

配置层更是早就字符串化了：`EduTeacherPeer.teacher: String`（hex，`core/config.rs:1880`）。

### 2.3 测试代码：4 处（随 feature 自动跳过）

- `src/edu/host.rs:440` — `SectionKey::new(iroh::SecretKey::generate().public(), ..)`（`#[cfg(test)]` 辅助）
- `src/agent/router.rs:1658 / 1678 / 1679` — 同上

### 2.4 文档注释：9 处（只改文字，不改逻辑）

`model.rs:8/108/116` · `mod.rs:342` · `store.rs:1580/1649/2208` · `config.rs:1854/1878`

---

## 三、兼容性核对：**全部安全** ✅

| 面 | 现状 | 换 `TeacherId` 后 |
|---|---|---|
| 白名单签名载荷 | `postcard::to_allocvec`，字段 `teacher: &str`（**hex 字符串**） | ✅ wire format **不变** |
| gossip `SectionMsg` | 携带 allowlist payload 的 postcard 字节 | ✅ 不受影响 |
| 数据库 | `edu_section_members.endpoint_id` / `edu_students.endpoint_id` 均 **TEXT（hex）** | ✅ 不变（需保证 hex 小写、无前缀） |
| 配置文件 | `EduTeacherPeer.teacher: String` | ✅ 已经是字符串 |

**唯一要小心的是 hex 编码必须与 iroh 的 `EndpointId` 完全一致**（32 字节 Ed25519 公钥，小写 hex，无 `0x` 前缀）—— 因为签名载荷里存的是字符串，改编码会导致**旧签名全部失效**。

---

## 四、最小接口设计

### 4.1 新增 `src/edu/ids.rs`（零 iroh 依赖）

```rust
/// 教师身份标识 = Ed25519 公钥（32 字节）。
/// 刻意不依赖 iroh：iroh 可选后仍需它做班键、白名单校验与 DB 落盘。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TeacherId([u8; 32]);

impl TeacherId {
    pub fn to_hex(&self) -> String;
    pub fn from_hex(s: &str) -> Result<Self, String>;
}
impl fmt::Display for TeacherId {}          // hex，与 iroh EndpointId 同格式
impl FromStr for TeacherId {}
impl Serialize / Deserialize for TeacherId  // hex string，非字节数组（保 wire 兼容）
```

配套（在第 ③ 层内，提供双向转换）：

```rust
#[cfg(feature = "p2p")]
impl From<iroh::EndpointId> for TeacherId { /* 32 字节拷贝 */ }
#[cfg(feature = "p2p")]
impl From<TeacherId> for iroh::EndpointId { /* 同上 */ }
```

### 4.2 编排层实际只用 7 个方法（实测）

对 `StudentRuntime` / `TeacherRuntime` 的调用面，`host.rs` + `client_app.rs` + `serve.rs` 合起来只有：

| 方法 | 是否需要网络 | `LocalBackend` 可否实现 |
|---|---|---|
| `ensure_session(section_id)` | 是 | ✅ 直连本地 runtime |
| `broadcast(&SectionKey, &SectionMsg)` | 是 | ✅ 本地广播 |
| `publish_allowlist(section_id)` | 是（发到 gossip） | ✅ 落库即可 |
| `announce(section_id, ..)` | 是 | ✅ |
| `next_event()` | 否（事件源） | ✅ |
| `set_answer_config(..)` | 否 | ✅ 纯配置 |
| `shutdown()` | 否 | ✅ |
| `node_id()` → `TeacherId` | 身份 | ✅ |

**建议 trait（示意）**：

```rust
#[async_trait]
pub trait SectionBackend: Send + Sync {
    fn node_id(&self) -> TeacherId;
    async fn ensure_session(&mut self, section_id: i64) -> anyhow::Result<()>;
    async fn broadcast(&mut self, key: &SectionKey, msg: &SectionMsg) -> anyhow::Result<()>;
    async fn publish_allowlist(&mut self, section_id: i64) -> anyhow::Result<SignedAllowlist>;
    async fn announce(&mut self, section_id: i64, text: &str) -> anyhow::Result<()>;
    fn set_answer_config(&mut self, ai: Option<Arc<AiConfig>>, teacher: String);
    async fn next_event(&mut self) -> Option<SectionEvent>;
    async fn shutdown(&mut self) -> anyhow::Result<()>;
}
```

⚠️ 注意 `next_event` 需 `&mut self` 且非 `Sync`（`StudentRuntime` 的既有约束），宿主必须独占一个 tokio task 驱动。

### 4.3 Cargo 改动

```toml
[features]
default = ["p2p"]
p2p = ["dep:iroh", "dep:iroh-gossip", "dep:iroh-blobs"]

[dependencies]
iroh = { version = "1.0", optional = true }
iroh-gossip = { version = "0.101", optional = true }
iroh-blobs = { version = "0.103", optional = true }
ed25519-dalek = { version = "0.13", features = ["rand_core"] }   # ⚠️ 阻塞项：从 iroh 重导出改为直接依赖
```

`[features]` 段目前**不存在**，需新建。`tests/edu_p2p_e2e.rs`（1032 行）需加 `required-features = ["p2p"]`。

---

## 五、工作量与风险

| 步骤 | 改动 | 风险 | 预估 |
|---|---|---|---|
| 1. 抽 `TeacherId` | 新增 `ids.rs`；`model.rs` 改 2 处；③ 层内加 `From` 转换 | **低** —— DB / wire 全部兼容（§三已核） | 0.5 天 |
| 2. 提 `ed25519-dalek` 为直接依赖 | `Cargo.toml` 1 行 + `allowlist.rs`/`authz.rs` 的 import | 低 | 1 小时 |
| 3. 定义 `SectionBackend` + `IrohBackend` | 新增 trait；`runtime.rs` 逻辑平移 | **中** —— 1,041 行要重新归属，但**不改行为** | 1–2 天 |
| 4. `LocalBackend` | 新增文件（单机直连，无需网络） | 中 —— 需定义"无 P2P 时课堂如何运转"的产品语义 | 1–2 天 |
| 5. feature 门控 + tests `required-features` | `mod.rs` 的 `#[cfg]` × 约 8 · `Cargo.toml` · `tests/edu_p2p_e2e.rs` | 低 | 0.5 天 |
| 6. A/B 体积与耗时实测 | `--no-default-features` release 构建 | 低 | 0.5 天（构建） |

**总计约 4–5 天**，其中步骤 3–4 是主要成本，且**步骤 4 是产品设计工作而非纯重构**。

---

## 六、建议的推进顺序

1. **先做 A/B 实测**（步骤 6，无需改任何代码）—— 拿到 lite 版的真实体积与构建耗时，再决定是否值得投入步骤 1–5。目前所有体积结论都基于 rlib 占比推算。
2. 若决定做，**按 1 → 2 → 3 → 5 推进**，先拿到「无 iroh 的真实改造面」，把步骤 4（`LocalBackend` 的产品语义）单独立项讨论。
3. **crate 边界仍可再议**：只有当"下次 iroh 升级要把破坏限制在一个目录"成为刚需时，才值得再做 workspace 拆分 —— 那时 `edu` 已经内部模块化，拆分成本会低很多。

---

> ⚠️ 本文**只记录实测数据与方案**，**未改动任何生产代码**。