//! rhermes-gui 前端页面（单文件 HTML/JS/CSS）
//!
//! 设计约束：
//! - 无 CDN、无外部资源 —— 目标机器可能完全离线
//! - 自写轻量 Markdown 渲染（标题/粗斜体/行内代码/围栏代码/列表/引用/表格/链接/hr）
//! - XSS 防护：先整体 HTML 转义，再叠加白名单标签；链接仅允许 http(s)
//! - 与 gateway gui 通道的 WS 协议见 gui/mod.rs 模块注释
//! - 重连后服务端重放最近事件（≈200 条），客户端先清空 DOM 再接收，避免重复

/// 内嵌聊天页面
pub const GUI_PAGE_HTML: &str = r##"<!DOCTYPE html>
<html lang="zh">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>RHermes GUI</title>
<style>
:root {
  --bg: #f5f6fa; --panel: #ffffff; --border: #e3e6ee;
  --accent: #4f6ef7; --accent-dark: #3d55d8;
  --text: #24292f; --muted: #8a91a5;
  --user-bubble: #4f6ef7; --ai-bubble: #ffffff;
  --ok: #2ea44f; --err: #d73a49; --warn: #b08800;
}
* { margin: 0; padding: 0; box-sizing: border-box; }
html, body { height: 100%; }
body {
  font-family: "Segoe UI", "Microsoft YaHei", -apple-system, sans-serif;
  background: var(--bg); color: var(--text);
  display: flex; flex-direction: column; overflow: hidden;
}
/* ── 顶栏 ── */
header {
  display: flex; align-items: center; gap: 10px;
  padding: 10px 16px; background: var(--panel);
  border-bottom: 1px solid var(--border); flex-shrink: 0;
}
header .logo { font-weight: 700; font-size: 15px; }
.pill {
  font-size: 12px; padding: 2px 10px; border-radius: 10px;
  background: #eef0f5; color: var(--muted); transition: all .2s;
}
.pill.on { background: #e6f6ec; color: var(--ok); }
.pill.off { background: #fdebeC; color: var(--err); }
.pill.mid { background: #fff6dd; color: var(--warn); }
header .spacer { flex: 1; }
header .addr { font-size: 12px; color: var(--muted); }
button {
  font: inherit; cursor: pointer; border: 1px solid var(--border);
  background: var(--panel); color: var(--text);
  padding: 4px 12px; border-radius: 6px; font-size: 13px;
}
button:hover { border-color: var(--accent); color: var(--accent); }
button.primary { background: var(--accent); border-color: var(--accent); color: #fff; }
button.primary:hover { background: var(--accent-dark); }
button:disabled { opacity: .45; cursor: not-allowed; }
/* ── 后端离线横幅 ── */
#backendBanner {
  display: none; padding: 8px 16px; font-size: 13px;
  background: #fff6dd; color: #7a5c00;
  border-bottom: 1px solid #f0e2b0; flex-shrink: 0;
}
#backendBanner button { margin-left: 10px; }
/* ── 聊天区 ── */
#chat { flex: 1; overflow-y: auto; padding: 18px 16px 8px; scroll-behavior: smooth; }
.row { display: flex; margin-bottom: 14px; }
.row.user { justify-content: flex-end; }
.bubble {
  max-width: min(78%, 720px); padding: 9px 14px;
  border-radius: 12px; font-size: 14px; line-height: 1.65;
  word-break: break-word; overflow-wrap: anywhere;
}
.row.user .bubble { background: var(--user-bubble); color: #fff; border-bottom-right-radius: 4px; }
.row.ai .bubble {
  background: var(--ai-bubble); border: 1px solid var(--border);
  border-bottom-left-radius: 4px;
}
.row.error .bubble { background: #fdebec; border: 1px solid #f5c6cb; color: var(--err); }
.bubble p { margin: 0 0 6px; } .bubble p:last-child { margin-bottom: 0; }
.bubble h1, .bubble h2, .bubble h3, .bubble h4 { margin: 8px 0 6px; line-height: 1.4; }
.bubble h1 { font-size: 18px; } .bubble h2 { font-size: 16px; }
.bubble h3 { font-size: 15px; } .bubble h4 { font-size: 14px; }
.bubble code {
  font-family: Consolas, "Courier New", monospace; font-size: 13px;
  background: rgba(79,110,247,.09); padding: 1px 5px; border-radius: 4px;
}
.bubble pre.code {
  position: relative; background: #f6f8fa; border: 1px solid var(--border);
  border-radius: 8px; padding: 10px 12px; margin: 8px 0; overflow-x: auto;
}
.bubble pre.code code { background: none; padding: 0; white-space: pre; display: block; }
.bubble pre.code .code-lang {
  font-size: 11px; color: var(--muted); margin-bottom: 4px;
  text-transform: uppercase; letter-spacing: .5px;
}
.row.user .bubble code { background: rgba(255,255,255,.22); }
.bubble ul, .bubble ol { margin: 4px 0 8px; padding-left: 22px; }
.bubble li { margin: 2px 0; }
.bubble blockquote {
  border-left: 3px solid var(--accent); padding: 2px 12px;
  margin: 6px 0; color: #5a6170; background: rgba(79,110,247,.05);
  border-radius: 0 6px 6px 0;
}
.bubble hr { border: none; border-top: 1px solid var(--border); margin: 10px 0; }
.bubble table { border-collapse: collapse; margin: 8px 0; font-size: 13px; }
.bubble th, .bubble td { border: 1px solid var(--border); padding: 4px 10px; }
.bubble th { background: #f6f8fa; }
.bubble a { color: var(--accent); }
/* ── 工具卡片 ── */
.toolcard {
  max-width: min(78%, 720px); margin: 0 0 10px;
  border: 1px solid var(--border); border-radius: 8px;
  background: var(--panel); font-size: 12.5px; overflow: hidden;
}
.toolcard .tc-head {
  display: flex; align-items: center; gap: 8px;
  padding: 6px 12px; background: #f6f8fa;
  font-family: Consolas, monospace;
}
.toolcard .tc-name { font-weight: 600; color: var(--accent-dark); }
.toolcard .tc-args {
  padding: 6px 12px; color: var(--muted);
  font-family: Consolas, monospace;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.toolcard .tc-status { margin-left: auto; }
.toolcard.done .tc-head { background: #e6f6ec; }
.toolcard.fail .tc-head { background: #fdebec; }
.spin {
  width: 12px; height: 12px; border: 2px solid #d7dce8;
  border-top-color: var(--accent); border-radius: 50%;
  animation: spin .8s linear infinite;
}
@keyframes spin { to { transform: rotate(360deg); } }
/* ── 思考中指示 ── */
.thinking { color: var(--muted); font-size: 13px; padding: 4px 2px 10px; }
.thinking .dot { animation: blink 1.2s infinite; }
.thinking .dot:nth-child(2) { animation-delay: .2s; }
.thinking .dot:nth-child(3) { animation-delay: .4s; }
@keyframes blink { 0%,80%,100% { opacity: .25; } 40% { opacity: 1; } }
/* ── 输入区 ── */
#inputbar {
  display: flex; gap: 10px; align-items: flex-end;
  padding: 12px 16px; background: var(--panel);
  border-top: 1px solid var(--border); flex-shrink: 0;
}
#input {
  flex: 1; resize: none; font: inherit; font-size: 14px;
  border: 1px solid var(--border); border-radius: 10px;
  padding: 9px 12px; max-height: 160px; outline: none;
  font-family: inherit; line-height: 1.5;
}
#input:focus { border-color: var(--accent); }
#send { padding: 9px 22px; }
/* ── 底部状态栏 ── */
#statusbar {
  display: flex; gap: 16px; padding: 4px 16px; font-size: 11.5px;
  color: var(--muted); background: var(--panel);
  border-top: 1px solid var(--border); flex-shrink: 0;
}
</style>
</head>
<body>
<header>
  <span class="logo">🧭 RHermes GUI</span>
  <span class="pill mid" id="pill">连接中…</span>
  <span class="spacer"></span>
  <span class="addr" id="addr"></span>
  <button id="btnStartBackend" style="display:none">▶ 启动后端</button>
  <button id="btnClear" title="清空当前窗口显示（不影响服务端会话）">清屏</button>
</header>
<div id="backendBanner">
  ⚠ 后端 gateway 未运行 — 无法收发消息。
  <button class="primary" id="btnStartBackend2">一键启动</button>
</div>
<div id="chat"></div>
<div id="inputbar">
  <textarea id="input" rows="1" placeholder="发消息给 RHermes…（Enter 发送，Shift+Enter 换行）"></textarea>
  <button class="primary" id="send">发送</button>
</div>
<div id="statusbar">
  <span id="stTokens">tokens: —</span>
  <span id="stMsgs">消息: 0</span>
  <span style="flex:1"></span>
  <span id="stState"></span>
</div>

<script>
"use strict";
(function () {
  // ── 元素 ──
  const $ = (id) => document.getElementById(id);
  const chatEl = $("chat"), inputEl = $("input"), sendBtn = $("send");
  const pillEl = $("pill"), bannerEl = $("backendBanner");
  const stTokens = $("stTokens"), stMsgs = $("stMsgs"), stState = $("stState");

  // ── 状态 ──
  let cfg = null;            // /gui-config 结果
  let ws = null;             // WebSocket
  let wsOnline = false;      // 已通过 auth+hello
  let retryDelay = 1000;     // 重连退避
  let reconnectTimer = null;
  let chatId = localStorage.getItem("rhermes_gui_chat") || "";
  if (!chatId) {
    chatId = "gui-" + Math.random().toString(36).slice(2, 10);
    localStorage.setItem("rhermes_gui_chat", chatId);
  }
  // 流式缓冲
  let streamText = "", streamEl = null, streamRenderQueued = false;
  // 打开的工具卡片：id → {el, name}
  const openTools = new Map();
  // 计数
  let tokIn = 0, tokOut = 0, msgCount = 0;

  // ── 工具函数 ──
  function esc(s) {
    return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }
  function scrollBottom() { chatEl.scrollTop = chatEl.scrollHeight; }
  function setStatus(mode, label) {
    pillEl.className = "pill " + mode;
    pillEl.textContent = label;
    inputEl.disabled = !wsOnline;
    sendBtn.disabled = !wsOnline;
  }
  function updateCounters() {
    stTokens.textContent = "tokens: ↑" + tokIn + " ↓" + tokOut;
    stMsgs.textContent = "消息: " + msgCount;
  }
  function clearStream() {
    if (streamEl) { finalizeStream(); }
  }
  function finalizeStream() {
    if (!streamEl) return;
    const el = streamEl;
    streamEl = null; streamText = "";
    el.innerHTML = md(streamDoneText);
  }
  let streamDoneText = "";

  // ── 轻量 Markdown 渲染 ──
  function inline(s) {
    return s
      .replace(/`([^`]+)`/g, "<code>$1</code>")
      .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
      .replace(/(^|[\s(（])\*([^*\n]+)\*/g, "$1<em>$2</em>")
      .replace(/\[([^\]]+)\]\((https?:[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
  }
  function md(src) {
    if (!src) return "";
    // 1. 提取围栏代码块
    const codeBlocks = [];
    src = src.replace(/```([\w+#-]*)[ \t]*\n?([\s\S]*?)```/g, function (m, lang, code) {
      codeBlocks.push({ lang: lang, code: code });
      return "\u0000B" + (codeBlocks.length - 1) + "\u0000";
    });
    // 2. 整体转义
    src = esc(src);
    // 3. 行级解析
    const lines = src.split("\n");
    let html = "", i = 0;
    const isUl = (l) => /^[-*] /.test(l);
    const isOl = (l) => /^\d+\. /.test(l);
    while (i < lines.length) {
      const line = lines[i];
      if (!line.trim()) { i++; continue; }
      // 标题
      const h = line.match(/^(#{1,4}) (.+)$/);
      if (h) {
        const lv = h[1].length;
        html += "<h" + lv + ">" + inline(h[2]) + "</h" + lv + ">";
        i++; continue;
      }
      // 分隔线
      if (/^\s*(---+|\*\*\*+)\s*$/.test(line)) { html += "<hr>"; i++; continue; }
      // 引用
      if (/^&gt; /.test(line)) {
        const buf = [];
        while (i < lines.length && /^&gt; /.test(lines[i])) {
          buf.push(lines[i].replace(/^&gt; /, "")); i++;
        }
        html += "<blockquote>" + inline(buf.join("<br>")) + "</blockquote>";
        continue;
      }
      // 无序列表
      if (isUl(line)) {
        html += "<ul>";
        while (i < lines.length && isUl(lines[i])) {
          html += "<li>" + inline(lines[i].slice(2)) + "</li>"; i++;
        }
        html += "</ul>"; continue;
      }
      // 有序列表
      if (isOl(line)) {
        html += "<ol>";
        while (i < lines.length && isOl(lines[i])) {
          html += "<li>" + inline(lines[i].replace(/^\d+\. /, "")) + "</li>"; i++;
        }
        html += "</ol>"; continue;
      }
      // 表格
      if (/^\|.*\|\s*$/.test(line) && i + 1 < lines.length && /^\|[\s:|-]+\|\s*$/.test(lines[i + 1])) {
        const parseRow = (l) => l.replace(/^\||\|\s*$/g, "").split("|").map((c) => c.trim());
        const head = parseRow(line);
        i += 2;
        let rows = [];
        while (i < lines.length && /^\|.*\|\s*$/.test(lines[i])) {
          rows.push(parseRow(lines[i])); i++;
        }
        html += "<table><tr>" + head.map((c) => "<th>" + inline(c) + "</th>").join("") + "</tr>";
        for (const r of rows) {
          html += "<tr>" + r.map((c) => "<td>" + inline(c) + "</td>").join("") + "</tr>";
        }
        html += "</table>"; continue;
      }
      // 普通段落
      html += "<p>" + inline(line) + "</p>";
      i++;
    }
    // 4. 还原代码块
    html = html.replace(/\u0000B(\d+)\u0000/g, function (m, idx) {
      const b = codeBlocks[+idx];
      return '<pre class="code"><div class="code-lang">' + esc(b.lang || "") +
        '</div><code>' + esc(b.code.replace(/\n$/, "")) + "</code></pre>";
    });
    return html;
  }

  // ── DOM 构建 ──
  function addUserBubble(text) {
    clearStream();
    const row = document.createElement("div");
    row.className = "row user";
    const b = document.createElement("div");
    b.className = "bubble";
    b.textContent = text;
    row.appendChild(b); chatEl.appendChild(row);
    msgCount++; updateCounters(); scrollBottom();
  }
  function ensureStream() {
    if (streamEl) return streamEl;
    hideThinking();
    const row = document.createElement("div");
    row.className = "row ai";
    const b = document.createElement("div");
    b.className = "bubble";
    row.appendChild(b); chatEl.appendChild(row);
    streamEl = b; streamText = ""; streamDoneText = "";
    return b;
  }
  function queueStreamRender() {
    if (streamRenderQueued || !streamEl) return;
    streamRenderQueued = true;
    requestAnimationFrame(() => {
      streamRenderQueued = false;
      if (streamEl) { streamEl.innerHTML = md(streamText); scrollBottom(); }
    });
  }
  function addAiBubble(text) {
    clearStream();
    const row = document.createElement("div");
    row.className = "row ai";
    const b = document.createElement("div");
    b.className = "bubble";
    b.innerHTML = md(text);
    row.appendChild(b); chatEl.appendChild(row);
    msgCount++; updateCounters(); scrollBottom();
  }
  function addErrorBubble(text) {
    clearStream();
    const row = document.createElement("div");
    row.className = "row error";
    const b = document.createElement("div");
    b.className = "bubble";
    b.textContent = text;
    row.appendChild(b); chatEl.appendChild(row);
    scrollBottom();
  }
  let thinkingEl = null;
  function showThinking() {
    if (thinkingEl) return;
    thinkingEl = document.createElement("div");
    thinkingEl.className = "thinking";
    thinkingEl.innerHTML = "思考中<span class='dot'>.</span><span class='dot'>.</span><span class='dot'>.</span>";
    chatEl.appendChild(thinkingEl); scrollBottom();
  }
  function hideThinking() {
    if (thinkingEl) { thinkingEl.remove(); thinkingEl = null; }
  }
  function addToolCards(calls) {
    clearStream(); hideThinking();
    for (const c of calls) {
      const card = document.createElement("div");
      card.className = "toolcard";
      const head = document.createElement("div");
      head.className = "tc-head";
      const spin = document.createElement("div"); spin.className = "spin";
      const name = document.createElement("span"); name.className = "tc-name"; name.textContent = c.name;
      const status = document.createElement("span"); status.className = "tc-status"; status.textContent = "运行中";
      head.appendChild(spin); head.appendChild(name); head.appendChild(status);
      const args = document.createElement("div");
      args.className = "tc-args";
      args.textContent = (c.arguments || "").slice(0, 200);
      args.title = c.arguments || "";
      card.appendChild(head); card.appendChild(args);
      chatEl.appendChild(card);
      openTools.set(c.id || (c.name + "#" + openTools.size), { el: card, name: c.name });
    }
    scrollBottom();
  }
  function completeToolCard(name, durationMs, success) {
    for (const [id, t] of openTools) {
      if (t.name === name) {
        openTools.delete(id);
        t.el.classList.add(success ? "done" : "fail");
        const st = t.el.querySelector(".tc-status");
        st.textContent = (success ? "✅ " : "❌ ") + durationMs + "ms";
        return;
      }
    }
  }

  // ── WS 消息处理 ──
  function handleMsg(v) {
    switch (v.type) {
      case "hello":
        wsOnline = true; retryDelay = 1000;
        setStatus("on", "已连接");
        bannerEl.style.display = "none";
        $("btnStartBackend").style.display = "none";
        // 重连/刷新：清空 DOM，服务端随后重放最近事件
        chatEl.innerHTML = "";
        break;
      case "user":
        addUserBubble(v.text || "");
        if (wsOnline) showThinking();
        break;
      case "chunk":
        streamDoneText += v.text || "";
        const b = ensureStream();
        streamText = streamDoneText;
        queueStreamRender();
        break;
      case "tool_calls":
        addToolCards(v.calls || []);
        break;
      case "tool_result":
        completeToolCard(v.name, v.duration_ms || 0, !!v.success);
        break;
      case "usage":
        tokIn += v.prompt_tokens || 0;
        tokOut += v.completion_tokens || 0;
        updateCounters();
        break;
      case "reply":
        hideThinking();
        addAiBubble(v.text || "");
        break;
      case "notice":
        hideThinking();
        addAiBubble(v.text || "");
        break;
      case "done":
        hideThinking();
        clearStream();
        break;
      case "error":
        hideThinking();
        addErrorBubble(v.message || "未知错误");
        break;
      default:
        break; // pong 等，忽略
    }
  }

  // ── 连接管理 ──
  function connect() {
    if (!cfg) return;
    setStatus("mid", "连接中…");
    try { if (ws) { ws.onclose = null; ws.close(); } } catch (e) {}
    ws = new WebSocket(cfg.backend_ws.replace(/\/+$/, "") + "/ws");
    ws.onopen = () => {
      ws.send(JSON.stringify({ type: "auth", token: cfg.token || "", chat_id: chatId }));
    };
    ws.onmessage = (e) => {
      try { handleMsg(JSON.parse(e.data)); } catch (err) { /* 非 JSON 忽略 */ }
    };
    ws.onclose = () => {
      wsOnline = false;
      setStatus("off", "离线");
      bannerEl.style.display = cfg && cfg.token_required && !cfg.token ? "none" : "";
      scheduleReconnect();
    };
    ws.onerror = () => { try { ws.close(); } catch (e) {} };
  }
  function scheduleReconnect() {
    if (reconnectTimer) return;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      connect();
      retryDelay = Math.min(retryDelay * 1.5, 10000);
    }, retryDelay);
  }
  // 心跳保活：30s 一 ping
  setInterval(() => {
    if (ws && ws.readyState === 1) {
      try { ws.send(JSON.stringify({ type: "ping" })); } catch (e) {}
    }
  }, 30000);

  // ── 发送 ──
  function send() {
    const text = inputEl.value.trim();
    if (!text || !wsOnline) return;
    inputEl.value = "";
    autosize();
    ws.send(JSON.stringify({ type: "chat", text: text }));
    // user 气泡由服务端 user 事件回显（保证重连重放后历史一致）
  }
  function autosize() {
    inputEl.style.height = "auto";
    inputEl.style.height = Math.min(inputEl.scrollHeight, 160) + "px";
  }
  sendBtn.addEventListener("click", send);
  inputEl.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); send(); }
  });
  inputEl.addEventListener("input", autosize);

  // ── 顶栏按钮 ──
  $("btnClear").addEventListener("click", () => { chatEl.innerHTML = ""; });
  async function startBackend() {
    const btns = [$("btnStartBackend"), $("btnStartBackend2")];
    btns.forEach((b) => { b.disabled = true; b.textContent = "启动中…"; });
    try {
      const r = await fetch("/start-backend", { method: "POST" });
      const j = await r.json();
      bannerEl.firstChild.textContent = j.ok ? "⏳ gateway 启动中，等待自动重连…" : ("❌ " + j.message);
    } catch (e) {
      bannerEl.firstChild.textContent = "❌ 启动请求失败: " + e;
    }
    btns.forEach((b) => { b.disabled = false; b.textContent = "一键启动"; });
    setTimeout(connect, 4000);
  }
  $("btnStartBackend").addEventListener("click", startBackend);
  $("btnStartBackend2").addEventListener("click", startBackend);

  // ── 启动 ──
  fetch("/gui-config").then((r) => r.json()).then((j) => {
    cfg = j;
    $("addr").textContent = cfg.backend_ws;
    if (!cfg.backend_alive || (cfg.token_required && !cfg.token)) {
      bannerEl.style.display = "";
    }
    connect();
  }).catch(() => {
    setStatus("off", "配置加载失败");
  });
})();
</script>
</body>
</html>"##;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 页面必须自包含：不允许出现外部资源引用（CDN 禁令）
    #[test]
    fn page_has_no_external_resources() {
        assert!(!GUI_PAGE_HTML.contains("http://cdn"));
        assert!(!GUI_PAGE_HTML.contains("https://unpkg"));
        assert!(!GUI_PAGE_HTML.contains("src=\"http"));
        assert!(!GUI_PAGE_HTML.contains("href=\"http")); // <link> 外链样式
        // 自写 Markdown：不引入 marked / highlight.js
        assert!(!GUI_PAGE_HTML.to_lowercase().contains("marked"));
        assert!(!GUI_PAGE_HTML.to_lowercase().contains("highlight.js"));
    }

    /// 页面基本结构完整
    #[test]
    fn page_has_essential_parts() {
        assert!(GUI_PAGE_HTML.contains("id=\"chat\""));
        assert!(GUI_PAGE_HTML.contains("id=\"input\""));
        assert!(GUI_PAGE_HTML.contains("/ws"));
        assert!(GUI_PAGE_HTML.contains("\"auth\""));
        assert!(GUI_PAGE_HTML.contains("tool_calls"));
    }
}
