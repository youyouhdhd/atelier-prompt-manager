import { buildJigsawPath, installJigsawDrag, watchJigsawOutlines } from "./jigsaw.js";
import { LocalWorkspace, operationId, post, request } from "./workbench.js";
import { modelPatchPanel } from "./model-patches.js";

(() => {
  "use strict";

  /* ==================== 1. Web Audio 磁吸微声效 ==================== */
  let soundOn = true;
  let audioCtx = null;
  function tone(kind) {
    if (!soundOn) return;
    try {
      if (!audioCtx) audioCtx = new (window.AudioContext || window.webkitAudioContext)();
      if (audioCtx.state === "suspended") audioCtx.resume();
      const t = audioCtx.currentTime;
      const o = audioCtx.createOscillator();
      const g = audioCtx.createGain();
      o.connect(g); g.connect(audioCtx.destination);
      if (kind === "snap") {
        o.type = "triangle"; o.frequency.setValueAtTime(300, t); o.frequency.exponentialRampToValueAtTime(620, t + 0.025);
        g.gain.setValueAtTime(0.06, t); g.gain.exponentialRampToValueAtTime(0.001, t + 0.048);
        o.start(t); o.stop(t + 0.052);
      } else if (kind === "tick") {
        o.type = "sine"; o.frequency.setValueAtTime(500, t);
        g.gain.setValueAtTime(0.024, t); g.gain.exponentialRampToValueAtTime(0.001, t + 0.018);
        o.start(t); o.stop(t + 0.022);
      } else if (kind === "detach") {
        o.type = "triangle"; o.frequency.setValueAtTime(380, t); o.frequency.exponentialRampToValueAtTime(185, t + 0.04);
        g.gain.setValueAtTime(0.052, t); g.gain.exponentialRampToValueAtTime(0.001, t + 0.052);
        o.start(t); o.stop(t + 0.056);
      } else if (kind === "stamp") {
        o.type = "sine"; o.frequency.setValueAtTime(220, t); o.frequency.exponentialRampToValueAtTime(115, t + 0.08);
        g.gain.setValueAtTime(0.085, t); g.gain.exponentialRampToValueAtTime(0.001, t + 0.14);
        o.start(t); o.stop(t + 0.15);
      }
    } catch (_) {}
  }

  /* ==================== 2. 工具函数与精确 SVG 互补拼图路径生成器 ==================== */
  const enc = new TextEncoder();
  const byteLen = (s) => enc.encode(s || "").length;
  const fmtBytes = (b) => b >= 1024 ? (b / 1024).toFixed(2) + " KiB" : b + " B";
  const esc = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  const pad2 = (n) => String(n).padStart(2, "0");
  const paintedHtml = new WeakMap();
  function paintHtml(element, html) {
    if (paintedHtml.get(element) === html) return false;
    element.innerHTML = html;
    paintedHtml.set(element, html);
    return true;
  }

  const pieceMetrics = new WeakMap();
  function pieceStats(piece) {
    let metrics = pieceMetrics.get(piece);
    if (metrics?.body !== piece.body) {
      metrics = { body: piece.body, bytes: byteLen(piece.body), summary: summarize(piece.body) };
      pieceMetrics.set(piece, metrics);
    }
    return metrics;
  }

  // Format file-system paths for reading and copying. The API keeps the original path.
  function displayPath(path = "") {
    if (typeof path !== "string") return "";
    if (!live || !/^(?:[a-z]:[\\/]|[\\/]{2}[^\\/])/i.test(path)) return path;
    return path.replace(/\//g, "\\")
      .replace(/^\\\\\?\\UNC\\/i, "\\\\")
      .replace(/^\\\\\?\\(?=[a-z]:\\)/i, "");
  }

  const pathName = (path) => path?.split(/[\\/]/).at(-1) || "";
  const displayPathHtml = (path) => esc(displayPath(path));

  function hashHex(str) {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) { h ^= str.charCodeAt(i); h = Math.imul(h, 16777619); }
    return (h >>> 0).toString(16).padStart(8, "0");
  }
  function stampNow() {
    const d = new Date();
    return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  }
  function summarize(body) {
    let first = "";
    for (const [raw] of (body || "").matchAll(/[^\r\n]+/g)) {
      const line = raw.replace(/^#+\s*|^[-*]\s*/, "").trim();
      if (!line) continue;
      if (first) return line;
      first = line;
    }
    return first || "空白正文";
  }

  /**
   * 精确零误差互补拼图轮廓生成器（W = 400, 主体 y: 0..104, 凹凸葫芦耳深 22px）
   * 顶部凹槽与底部凸耳使用数学 100% 相同的贝塞尔曲线，实现 0.000px 严丝合缝咬合！
   */
  function diffLines(oldStr, newStr) {
    const a = (oldStr || "").replace(/\r\n/g, "\n").split("\n");
    const b = (newStr || "").replace(/\r\n/g, "\n").split("\n");
    const n = a.length, m = b.length;
    const dp = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        dp[i][j] = a[i] === b[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    const res = [];
    let i = 0, j = 0, la = 1, lb = 1;
    while (i < n && j < m) {
      if (a[i] === b[j]) { res.push({ t: "eq", ln: lb, s: b[j] }); i++; j++; la++; lb++; }
      else if (dp[i + 1][j] >= dp[i][j + 1]) { res.push({ t: "del", ln: la, s: a[i] }); i++; la++; }
      else { res.push({ t: "add", ln: lb, s: b[j] }); j++; lb++; }
    }
    while (i < n) res.push({ t: "del", ln: la++, s: a[i++] });
    while (j < m) res.push({ t: "add", ln: lb++, s: b[j++] });
    return res;
  }

  /* ==================== 3. 内置 + 可拓展自定义 Agent 模板库 ==================== */
  const BUILTIN_AGENT_TEMPLATES = {
    codex: {
      id: "codex", name: "Codex", enabled: true, custom: false,
      userFile: "~/.codex/AGENTS.md", projectFile: "AGENTS.override.md", baseFile: "AGENTS.md",
      projectMode: "replace-override", limitBytes: 32768, eol: "CRLF",
      plainDesc: "在项目目录生成私有文件 <code>AGENTS.override.md</code>，自动把原 <code>AGENTS.md</code> 全文保留在顶部，并写入本机 <code>.git/info/exclude</code>，绝不改动团队原件。"
    },
    claude: {
      id: "claude", name: "Claude Code", enabled: true, custom: false,
      userFile: "~/.claude/CLAUDE.md", projectFile: "CLAUDE.local.md", baseFile: "CLAUDE.md",
      projectMode: "additive-local", limitBytes: 24576, eol: "LF",
      plainDesc: "写入 <code>CLAUDE.local.md</code>，与原 <code>CLAUDE.md</code> 原生叠加加载，原件一字不改，自动写入本机排除清单。"
    },
    dsh: {
      id: "dsh", name: "DeepSeek Harness", enabled: true, custom: false,
      userFile: "~/.dsh/AGENTS.md", projectFile: "AGENTS.local.md", baseFile: "AGENTS.md",
      projectMode: "additive-local", limitBytes: 28672, eol: "LF",
      plainDesc: "写入 <code>AGENTS.local.md</code>，保留原 <code>AGENTS.md</code> 原生叠加生效，自动写入本机排除清单。"
    },
    antigravity: {
      id: "antigravity", name: "Antigravity", enabled: true, custom: false,
      userFile: "~/.gemini/GEMINI.md", projectFile: ".agents/rules/local-prompts.md", baseFile: "",
      projectMode: "dir-frontmatter", limitBytes: 24000, eol: "CRLF",
      defaultFm: "---\ndescription: 本地项目提示词拼图规则\ntrigger: always_on\n---",
      plainDesc: "在 <code>.agents/rules/</code> 下生成独立私有规则文件，锁定顶部 YAML Frontmatter 并盯紧单文件 24,000 B 上限。"
    },
    cursor: {
      id: "cursor", name: "Cursor", enabled: true, custom: false,
      userFile: "~/.cursor/global_rules.md", projectFile: ".cursor/rules/local-prompts.mdc", baseFile: "",
      projectMode: "dir-frontmatter", limitBytes: 24576, eol: "LF",
      defaultFm: "---\ndescription: 本地个人项目约定\nglobs: \"src/**/*\"\nalwaysApply: true\n---",
      plainDesc: "在 <code>.cursor/rules/</code> 下生成独立 <code>.mdc</code> 规则文件，锁定顶部触发字段 <code>alwaysApply / globs</code>。"
    },
    // 以下为内置扩展预设（默认收起，可在「自定义 Agent」中一键开启！）
    windsurf: {
      id: "windsurf", name: "Windsurf", enabled: false, custom: false,
      userFile: "~/.codeium/windsurf/memories/global_rules.md", projectFile: ".windsurf/rules/local-prompts.md", baseFile: "",
      projectMode: "dir-frontmatter", limitBytes: 24576, eol: "LF",
      defaultFm: "---\ntrigger: always_on\ndescription: 本地项目提示词规则\n---",
      plainDesc: "在 <code>.windsurf/rules/</code> 生成私有规则文件，保留团队既有规则不冲突。"
    },
    opencode: {
      id: "opencode", name: "OpenCode", enabled: false, custom: false,
      userFile: "~/.config/opencode/AGENTS.md", projectFile: "AGENTS.local.md", baseFile: "AGENTS.md",
      projectMode: "additive-local", limitBytes: 32768, eol: "LF",
      plainDesc: "写入 <code>AGENTS.local.md</code> 与原 <code>AGENTS.md</code> 叠加，不修改团队原文件。"
    },
    cline: {
      id: "cline", name: "Cline / Roo Code", enabled: false, custom: false,
      userFile: "~/Documents/Cline/Rules/global.md", projectFile: ".clinerules/local-prompts.md", baseFile: "",
      projectMode: "managed-block", limitBytes: 32768, eol: "LF",
      plainDesc: "在 <code>.clinerules/</code> 规则目录下生成独立私有 Markdown 文件。"
    },
    gemini_cli: {
      id: "gemini_cli", name: "Gemini CLI", enabled: false, custom: false,
      userFile: "~/.gemini/GEMINI.md", projectFile: "GEMINI.md", baseFile: "",
      projectMode: "managed-block", limitBytes: 32768, eol: "LF",
      plainDesc: "生成项目 <code>GEMINI.md</code> 的规则正文，保留既有手写内容。"
    }
  };

  const MODE_PLAIN_DESC = {
    "replace-override": (pf, bf) => `在项目目录生成私有文件 <code>${esc(pf)}</code>，自动将原 <code>${esc(bf || "AGENTS.md")}</code> 保留在顶部，并排除出 Git。`,
    "additive-local": (pf, bf) => `写入独立私有文件 <code>${esc(pf)}</code>，与原 <code>${esc(bf || "主规则文件")}</code> 原生叠加，原件一字不改。`,
    "dir-frontmatter": (pf) => `在规则目录写入 <code>${esc(pf)}</code>，自动锁定顶部 YAML Frontmatter 元数据不被破坏。`,
    "managed-block": (pf) => `在 <code>${esc(pf)}</code> 内用受控注释区块更新，完整保留区块外原有手写内容。`
  };

  const LAYER_STYLE = {
    global:  { zh: "全局",  face: "var(--p-global-face)",  edge: "var(--p-global-edge)",  swatch: "var(--c-global)" },
    agent:   { zh: "Agent", face: "var(--p-agent-face)",   edge: "var(--p-agent-edge)",   swatch: "var(--c-agent)" },
    project: { zh: "项目",  face: "var(--p-project-face)", edge: "var(--p-project-edge)", swatch: "var(--c-project)" },
    base:    { zh: "原件",  face: "var(--p-base-face)",    edge: "var(--p-base-edge)",    swatch: "var(--c-base)" },
    fm:      { zh: "头锁",  face: "var(--p-fm-face)",      edge: "var(--p-fm-edge)",      swatch: "var(--c-fm)" }
  };

  const SAMPLE_DIRS = [
    { name: "order-service", path: "~/projects/order-service", hint: "检测到既有 AGENTS.md 与 Git 仓库" },
    { name: "ai-workbench", path: "~/projects/ai-workbench", hint: "检测到 CLAUDE.md 与 .cursor/rules/" },
    { name: "rust-cli-kit", path: "~/projects/rust-cli-kit", hint: "检测到 AGENTS.md 与 Cargo.toml" },
    { name: "personal-notes", path: "~/notes/personal-notes", hint: "普通本地目录（无 Git）" }
  ];

  /* ==================== 4. 初始状态 ==================== */
  function createInitialState() {
    const pieces = {
      "g-zh": {
        id: "g-zh", layer: "global",
        title: "简体中文与结论前置",
        body: "## 表达与沟通基线\n- 所有回复、思考摘要与修改说明一律使用简体中文。\n- 结论前置，先交代最终结果与变更文件，再补充关键依据。"
      },
      "g-kiss": {
        id: "g-kiss", layer: "global",
        title: "KISS 最小改动原则",
        body: "## 工程简约原则\n- 严格遵循 KISS 原则，优先选择依赖最少、最易维护的实现路径。\n- 禁止顺手重构或重命名与本次需求无关的代码。"
      },
      "g-fact": {
        id: "g-fact", layer: "global",
        title: "事实为本与命令实证",
        body: "## 验证纪律\n- 汇报构建或测试结果时必须附带实际运行命令与输出结论。\n- 需求或路径存在歧义时先读取文件核实，严禁猜测。"
      },
      "a-scope": {
        id: "a-scope", layer: "agent",
        title: "修改范围与回归验证",
        body: "## Agent 执行约定\n- 修改核心逻辑前先写最小复现用例确认失败，再实施修复并复测。\n- 输出变更清单时明确列出受影响的文件路径与边界影响。"
      },
      "a-shell": {
        id: "a-shell", layer: "agent",
        title: "持久 Shell 与安全护栏",
        body: "## 工具执行与环境约束\n- 优先复用持久 Shell 会话运行构建与单测，保持上下文前缀稳定。\n- 执行删除或覆盖类命令前先展示受影响路径并等待确认。"
      },
      "a-lean": {
        id: "a-lean", layer: "agent",
        title: "精准检索与克制上下文",
        body: "## 检索纪律\n- 优先按符号名或精准关键词定位目标代码，避免无目的全仓扫描。\n- 单次变更超过 3 个文件时，先给 5 行以内的计划再动手。"
      },
      "p-rust": {
        id: "p-rust", layer: "project",
        title: "Rust 增量构建与格式检查",
        body: "## 桌面工具项目约定\n- 构建走增量编译 `cargo build --workspace`，不清理整个 target 目录。\n- 提交前必须通过 `cargo fmt --check` 与核心单元测试。"
      },
      "p-db": {
        id: "p-db", layer: "project",
        title: "数据迁移兼容与回滚约束",
        body: "## Schema 变更安全规范\n- 禁止在没有向后兼容迁移脚本的前提下删除现有表结构或索引。\n- 新增字段需明确默认值并附带可验证的回滚步骤。"
      },
      "p-doc": {
        id: "p-doc", layer: "project",
        title: "技术文档平实风格约束",
        body: "## 文档站写作约定\n- 保留既有章节锚点与相对链接，禁止无故改动一级标题。\n- 删除空洞套话与防御性免责句，所有判断绑定具体依据。"
      }
    };

    const globalItems = [
      { uid: "gi1", pieceId: "g-zh", enabled: true },
      { uid: "gi2", pieceId: "g-kiss", enabled: true },
      { uid: "gi3", pieceId: "g-fact", enabled: true }
    ];

    // 动态可自定义 Agent 注册表（从内置模板克隆）
    const agentConfigs = JSON.parse(JSON.stringify(BUILTIN_AGENT_TEMPLATES));
    const agentStates = {};
    Object.values(agentConfigs).forEach((cfg) => {
      agentStates[cfg.id] = {
        outerPrefix: cfg.id === "codex" ? "# Codex 本机终端手写备忘（区块外原样保留）\n- 环境：Windows 11 / PowerShell 7。\n" : "",
        outerSuffix: cfg.id === "codex" ? "\n# 底部手写约束（区块外原样保留）\n- 禁止在终端输出中回显任何本地密钥。" : "",
        mutedGlobalPieceIds: [],
        markerCorrupted: false,
        paused: false,
        items: []
      };
    });
    // 初始预装部分常用 Agent 拼图（且展示跨 Agent 共用！）
    agentStates.codex.items.push({ uid: "ac1", pieceId: "a-scope", enabled: true });
    agentStates.claude.items.push({ uid: "acl1", pieceId: "a-lean", enabled: true }, { uid: "acl2", pieceId: "a-scope", enabled: true });
    agentStates.dsh.items.push({ uid: "ad1", pieceId: "a-shell", enabled: true });
    agentStates.antigravity.items.push({ uid: "aa1", pieceId: "a-lean", enabled: true });

    const projects = {
      "proj-desktop": {
        id: "proj-desktop",
        name: "桌面工具",
        dir: "~/projects/desktop-app",
        enabledAgents: ["codex", "claude", "dsh", "cursor"],
        activeAgentId: "codex",
        eol: "LF",
        baseContentByFile: {
          "AGENTS.md": "# Desktop App 仓库原规范（AGENTS.md · 团队共享只读）\n- 主语言：Rust + Web 前端\n- 测试入口：`cargo test --lib`",
          "CLAUDE.md": "# Desktop App 基础指南（CLAUDE.md · 团队共享只读）\n- 核心引擎位于 `crates/core`，界面位于 `ui/`。"
        },
        pendingBaseUpdate: null,
        frontmatterByAgent: { cursor: BUILTIN_AGENT_TEMPLATES.cursor.defaultFm },
        paused: false,
        items: [
          { uid: "pd1", pieceId: "p-rust", enabled: true },
          { uid: "pd2", pieceId: "p-db", enabled: true }
        ]
      },
      "proj-docs": {
        id: "proj-docs",
        name: "文档站",
        dir: "~/projects/docs-site",
        enabledAgents: ["antigravity"],
        activeAgentId: "antigravity",
        eol: "CRLF",
        baseContentByFile: {},
        pendingBaseUpdate: null,
        frontmatterByAgent: { antigravity: "---\ndescription: 文档站中文写作与校对基线\ntrigger: always_on\n---" },
        paused: false,
        items: [{ uid: "pdoc1", pieceId: "p-doc", enabled: true }]
      }
    };

    const s = {
      pieces,
      globalItems,
      agentConfigs,
      agentStates,
      projects,
      nav: { kind: "project", id: "proj-desktop" },
      selectedUid: "pd1",
      libVisible: true,
      layerFilter: "all",
      search: "",
      rightView: "detail",
      wholeSubView: "folio",
      showInheritedInProjectBoard: true, // 新增：项目视图拼图板直接可开关「叠加显示全局与所选 Agent 拼图」！
      expandedWholeUids: {}, // 整体显示中原地局部展开的拼图集合
      scrollMemory: {}, // 右栏各上下文滚动位置记忆，切换视图永不回顶
      boardScrollMemory: {}, // 中栏拼图板滚动位置记忆
      justSnappedUid: null,
      disk: {},
      diskHash: {},
      extConflict: {},
      fileSnaps: {},
      globalSnaps: [],
      workspaceSnaps: [],
      seq: 600
    };

    allPhysicalKeys(s).forEach((k) => {
      const c = compileByKey(s, k);
      s.disk[k] = c.fullText;
      s.diskHash[k] = hashHex(c.fullText);
      s.fileSnaps[k] = [{
        id: "origin-" + k, kind: "origin", time: "2026-12-08 02:00:00",
        note: "首次接入冻结原件（永久只读）", content: c.originBase || c.fullText
      }];
    });
    s.globalSnaps.push({ id: "gs-init", time: "2026-12-08 02:00:00", note: "初始全局通用基线（3 块拼图）", payload: JSON.stringify(s.globalItems) });
    s.workspaceSnaps.push({
      id: "ws-init", time: "2026-12-08 02:00:00", note: "初始工作区全库基线",
      pieceCount: Object.keys(s.pieces).length, projCount: Object.keys(s.projects).length,
      payload: JSON.stringify({ pieces: s.pieces, globalItems: s.globalItems, agentConfigs: s.agentConfigs, agentStates: s.agentStates, projects: s.projects })
    });
    return s;
  }

  /* ==================== 5. 编址与统一编译引擎 ==================== */
  const agentKey = (aid) => `agent:${aid}`;
  const projKey = (pid, aid) => `proj:${pid}:${aid}`;
  const activeAgentConfigs = (s) => Object.values(s.agentConfigs).filter((a) => a.enabled);

  function visibleAgentConfigs(s) {
    if (!live) return activeAgentConfigs(s);
    const imported = new Set(Object.values(s.importedSources || {}).flatMap(source => source.agents));
    const assigned = new Set(Object.values(s.projects).flatMap(project => project.enabledAgents));
    return Object.values(s.agentConfigs).filter(cfg => cfg.enabled || cfg.custom || imported.has(cfg.id) ||
      assigned.has(cfg.id) || s.agentStates[cfg.id]?.items.length || live.targets[agentKey(cfg.id)]);
  }

  const pendingImports = () => Object.entries(state.importedSources || {})
    .filter(([id, source]) => state.pieces[id] && !source.global && !source.agents.length);

  function allPhysicalKeys(s) {
    const keys = activeAgentConfigs(s).map((a) => agentKey(a.id));
    Object.values(s.projects).forEach((p) => {
      p.enabledAgents.forEach((aid) => { if (s.agentConfigs[aid]) keys.push(projKey(p.id, aid)); });
    });
    return keys;
  }

  function currentPhysicalKey(s) {
    if (s.nav.kind === "agent") return agentKey(s.nav.id);
    if (s.nav.kind === "project") {
      const p = s.projects[s.nav.id];
      return projKey(p.id, p.activeAgentId);
    }
    return null;
  }

  function compileByKey(s, key) {
    const result = live?.contexts[key];
    if (result?.preview && !live.dirty) {
      const project = key.startsWith("proj:");
      const [, id, agent] = key.split(":");
      const cfg = s.agentConfigs[agent || id];
      const p = project ? s.projects[id] : null;
      const labels = { global: "全局", agent: cfg.name, project: "项目", external: "区块外", team: "团队原件", frontmatter: "激活条件" };
      const segs = result.preview.segs.filter(seg => ["included", "activation-only", "native-source"].includes(seg.inclusion)).map((seg, index) => {
        const inherited = seg.source === "global" || (project && seg.source === "agent");
        const kind = seg.source === "team" ? (cfg.projectMode === "additive-local" ? "base-ref" : "base") :
          seg.source === "external" ? "outer" : seg.source === "frontmatter" ? "fm" : "piece";
        const uid = kind === "base" ? "__base__" : kind === "base-ref" ? "__base_ref__" : kind === "fm" ? "__fm__" :
          project && inherited ? `proj-inh:${agent}:${seg.pieceId || seg.uid}` :
          seg.source === "global" ? "inh:" + seg.pieceId : seg.uid || "source-" + index;
        return { ...seg, uid, markerUid: kind === "piece" ? seg.uid : null, kind, inherited, readonly: kind !== "piece",
          scopeLabel: seg.source === "agent" ? "Agent · " + cfg.name : labels[seg.source],
          layer: kind === "fm" ? "fm" : kind === "piece" ? (s.pieces[seg.pieceId]?.layer || seg.source) : "base" };
      });
      return { key, path: live.targets[key]?.path || (!project && result.nativeSourcePath) || (project ? p.dir + "/" + (cfg.projectFile || "") : cfg.userFile),
        label: project ? p.name + " · " + cfg.name : cfg.name, limitBytes: result.budgetBytes ?? 0,
        eol: p?.eol || cfg.eol, mode: cfg.projectMode, segs, managed: segs.filter(seg => seg.kind === "piece"),
        fullText: result.resultText ?? "", fileBytes: result.preview.fileBytes, effectiveBytes: result.preview.effectiveBytes,
        budgetUsedBytes: result.budgetUsedBytes };
    }
    if (key.startsWith("agent:")) {
      const aid = key.slice(6);
      const cfg = s.agentConfigs[aid];
      const ag = s.agentStates[aid];
      const eol = cfg.eol === "CRLF" ? "\r\n" : "\n";
      const segs = [];
      if (ag.outerPrefix) segs.push({ uid: "__pre__", kind: "outer", layer: "base", title: "区块外顶部手写内容", readonly: true, text: ag.outerPrefix.trim() });

      const managed = [];
      if (!ag.paused) {
        s.globalItems.forEach((gi) => {
          if (!gi.enabled || ag.mutedGlobalPieceIds.includes(gi.pieceId) || (live && state.importedSources?.[gi.pieceId]?.global)) return;
          const p = s.pieces[gi.pieceId];
          if (!p) return;
          managed.push({ uid: "inh:" + gi.pieceId, pieceId: gi.pieceId, inherited: true, kind: "piece", layer: "global", scopeLabel: "继承自全局", title: p.title, text: p.body.trim() });
        });
        ag.items.forEach((it) => {
          if (!it.enabled || (live && state.importedSources?.[it.pieceId]?.global)) return;
          const isPriv = Boolean(it.priv);
          const p = isPriv ? it.priv : s.pieces[it.pieceId];
          if (!p) return;
          managed.push({ uid: it.uid, pieceId: it.pieceId, kind: "piece", layer: isPriv ? "agent" : p.layer, scopeLabel: isPriv ? `${cfg.name} · 私有` : LAYER_STYLE[p.layer].zh, title: p.title, text: p.body.trim() });
        });
      }
      segs.push(...managed);
      if (ag.outerSuffix) segs.push({ uid: "__suf__", kind: "outer", layer: "base", title: "区块外底部手写内容", readonly: true, text: ag.outerSuffix.trim() });

      const chunks = [];
      if (ag.outerPrefix) chunks.push(ag.outerPrefix.trim());
      const bodyStr = managed.map((m) => m.text).join("\n\n");
      if (bodyStr) chunks.push(bodyStr);
      if (ag.outerSuffix) chunks.push(ag.outerSuffix.trim());
      const lf = chunks.length ? chunks.join("\n\n") + "\n" : "";
      const fullText = eol === "\r\n" ? lf.replace(/\n/g, "\r\n") : lf;
      return { key, label: `${cfg.name}（用户级）`, path: cfg.userFile, limitBytes: cfg.limitBytes, eol: cfg.eol, segs, managed, fullText, fileBytes: byteLen(fullText), effectiveBytes: byteLen(fullText), originBase: null };
    }

    const [, pid, aid] = key.split(":");
    const proj = s.projects[pid];
    const cfg = s.agentConfigs[aid];
    const eol = proj.eol === "CRLF" ? "\r\n" : "\n";
    const filePath = `${proj.dir.replace(/[\\/]+$/, "")}/${cfg.projectFile}`;
    const baseText = cfg.baseFile ? (proj.baseContentByFile[cfg.baseFile] || "") : "";
    const fmText = cfg.projectMode === "dir-frontmatter" ? (proj.frontmatterByAgent[aid] || cfg.defaultFm || "") : "";

    const segs = [];
    if (fmText) segs.push({ uid: "__fm__", kind: "fm", layer: "fm", title: "YAML Frontmatter（锁定置顶）", readonly: true, text: fmText.trim() });
    if (cfg.projectMode === "replace-override" && baseText) {
      segs.push({ uid: "__base__", kind: "base", layer: "base", title: `原文件基础层 · 并入 ${cfg.baseFile}`, readonly: true, text: baseText.trim() });
    } else if (cfg.projectMode === "additive-local" && baseText) {
      segs.push({ uid: "__base_ref__", kind: "base-ref", layer: "base", title: `同目录原件 · 原生叠加 ${cfg.baseFile}`, readonly: true, inFile: false, text: baseText.trim() });
    }

    const managed = [];
    if (!proj.paused) {
      proj.items.forEach((it) => {
        if (!it.enabled) return;
        const isPriv = Boolean(it.priv);
        const p = isPriv ? it.priv : s.pieces[it.pieceId];
        if (!p) return;
        managed.push({ uid: it.uid, pieceId: it.pieceId, kind: "piece", layer: isPriv ? "project" : p.layer, scopeLabel: isPriv ? "项目 · 私有" : LAYER_STYLE[p.layer].zh, title: p.title, text: p.body.trim() });
      });
    }
    segs.push(...managed);

    const chunks = [];
    if (fmText) chunks.push(fmText.trim());
    if (cfg.projectMode === "replace-override" && baseText) chunks.push(baseText.trim());
    const bodyStr = managed.map((m) => m.text).join("\n\n");
    if (bodyStr) chunks.push(bodyStr);
    const lf = chunks.length ? chunks.join("\n\n") + "\n" : "";
    const fullText = eol === "\r\n" ? lf.replace(/\n/g, "\r\n") : lf;
    const fileBytes = byteLen(fullText);
    const effectiveBytes = (cfg.projectMode === "additive-local" && baseText) ? fileBytes + byteLen(baseText) : fileBytes;
    return { key, label: `${proj.name} · ${cfg.name}`, path: filePath, limitBytes: cfg.limitBytes, eol: proj.eol, mode: cfg.projectMode, baseFile: cfg.baseFile, segs, managed, fullText, fileBytes, effectiveBytes, originBase: baseText || null };
  }

  let live = null;
  let patchPanel = null;
  let state = createInitialState();

  const patchReasons = {
    "patch-off": "补丁已关闭", "patch-retired": "补丁已下线",
    "patch-model-unset": "此补丁需要设置模型", "patch-mismatch": "版本不匹配",
    "patch-pending": "待复核", "patch-fixed": "新版已修复", "patch-revise": "需要改写",
    "native-source": "已由来源文件提供", "source-unverified": "来源未核对，暂不加入生成稿",
    "external-global-source": "全局原文件独立保留",
    "paused": "组合已暂停", "empty": "正文为空", "duplicate": "本层已有相同拼图", "inherited": "继承层已有相同拼图",
  };

  function pieceGate(key, uid, source) {
    const segment = !live?.dirty && live?.contexts[key]?.preview?.segs.find(seg => seg.uid === uid && seg.source === source);
    return {
      badge: segment && patchReasons[segment.inclusion],
      excluded: Boolean(segment && segment.inclusion !== "native-source" && patchReasons[segment.inclusion]),
    };
  }

  function globalBaseline() {
    const hasPatch = id => Object.hasOwn(state.modelPatches?.patches || {}, id);
    return state.globalItems.filter(i => i.enabled && state.pieces[i.pieceId] && !hasPatch(i.pieceId));
  }

  function markerLabel(uid, position, end = false) {
    return uid && live ?
      `<span class="piece-marker" title="拼图标识 ${esc(uid)}">第 ${position} 块${end ? "结束" : "开始"}</span>` : "";
  }
  function compositionSegments(compiled = null) {
    if (compiled) {
      const seen = new Set();
      return ["global", "agent", "project"].flatMap(source =>
        compiled.managed.filter(seg => seg.source === source)).filter(seg => {
        if (!seg.pieceId) return true;
        if (seen.has(seg.pieceId)) return false;
        seen.add(seg.pieceId);
        return true;
      });
    }
    return globalBaseline().flatMap(it => {
      const piece = state.pieces[it.pieceId];
      return piece.body.trim() ? [{
        uid: it.uid, markerUid: it.uid, source: "global", layer: "global",
        title: piece.title, text: piece.body, scopeLabel: "全局",
      }] : [];
    });
  }
  function compositionText(segs) {
    return segs.map(seg => seg.text.replace(/\n+$/, "")).join("\n\n");
  }

  function isKeyDirty(key) {
    if (live) {
      const target = live.targets[key];
      const data = live.contexts[key];
      return Boolean(target?.writeAvailable && target.owner === key &&
        (!data || live.dirty || data.error || data.baseChanged ||
          JSON.stringify(data.observedVersion) !== JSON.stringify(data.preview?.resultVersion)));
    }
    const compiled = compileByKey(state, key);
    if (compiled.fullText !== state.disk[key]) return true;
    if (key.startsWith("proj:")) {
      const pid = key.split(":")[1];
      if (state.projects[pid]?.pendingBaseUpdate) return true;
    }
    return false;
  }
  function isProjectDirty(pid) {
    return state.projects[pid].enabledAgents.some((aid) => state.agentConfigs[aid] && isKeyDirty(projKey(pid, aid)));
  }

  let assignments;
  function pieceAssignedSummary(pieceId) {
    if (!assignments) {
      assignments = new Map();
      const add = (items, label) => {
        for (const id of new Set(items.map(item => item.pieceId).filter(Boolean))) {
          if (!assignments.has(id)) assignments.set(id, []);
          assignments.get(id).push(label);
        }
      };
      add(state.globalItems, "全局");
      for (const cfg of visibleAgentConfigs(state)) add(state.agentStates[cfg.id].items, cfg.name);
      for (const project of Object.values(state.projects)) add(project.items, project.name);
    }
    return assignments.get(pieceId) || [];
  }

  function importScopes(source) {
    return [
      ...(source.global ? ["全局通用基线"] : []),
      ...source.agents.map(id => state.agentConfigs[id]?.name || id),
    ].join("、") || "待归属";
  }

  function sourceNotices(preview) {
    const reasons = new Map();
    for (const segment of preview?.segs || []) {
      if (segment.sourcePath) reasons.set(segment.pieceId, segment);
    }
    if (!reasons.size) return "";
    return `<p class="patch-help">本地来源与组合稿分别显示。导入拼图的编辑保存在工作区。</p>
    <ul class="source-notices">${[...reasons.values()].map(seg =>
      `<li>${esc(patchReasons[seg.inclusion])} · ${esc(seg.title)}<br><code>${displayPathHtml(seg.sourcePath)}</code></li>`
    ).join("")}</ul>`;
  }

  const hasExternalChange = (data) => data?.error?.code === "EXTERNAL_MODIFIED";

  function currentOwnItems() {
    if (state.nav.kind === "global") return state.globalItems;
    if (state.nav.kind === "agent") return state.agentStates[state.nav.id].items;
    return state.projects[state.nav.id].items;
  }

  function ensureSelection() {
    if (state.selectedUid && state.selectedUid.startsWith("lib:") && state.pieces[state.selectedUid.slice(4)]) return;
    if (state.selectedUid && state.selectedUid.startsWith("proj-inh:")) return;
    const own = currentOwnItems();
    const valid = new Set(own.map((i) => i.uid));
    if (state.nav.kind === "agent") {
      state.globalItems.forEach((gi) => { if (gi.enabled) valid.add("inh:" + gi.pieceId); });
    } else if (state.nav.kind === "project") {
      const p = state.projects[state.nav.id];
      const cfg = state.agentConfigs[p.activeAgentId];
      if (cfg.projectMode === "dir-frontmatter") valid.add("__fm__");
      if (cfg.projectMode === "replace-override" && p.baseContentByFile[cfg.baseFile]) valid.add("__base__");
      if (cfg.projectMode === "additive-local" && p.baseContentByFile[cfg.baseFile]) valid.add("__base_ref__");
    }
    if (!state.selectedUid || !valid.has(state.selectedUid)) {
      state.selectedUid = own[0]?.uid || [...valid][0] || null;
    }
  }

  function toast(msg) {
    const bay = document.getElementById("toast-bay");
    const el = document.createElement("div");
    el.className = "toast-item";
    el.textContent = msg;
    bay.appendChild(el);
    setTimeout(() => {
      el.style.opacity = "0"; el.style.transform = "translateY(6px)"; el.style.transition = "all 180ms ease";
      setTimeout(() => el.remove(), 200);
    }, 2800);
  }

  let lastDetailScrollKey = "";
  let lastBoardScrollKey = "";

  function currentNavContextKey() {
    if (state.nav.kind === "project") {
      const p = state.projects[state.nav.id];
      return `project:${state.nav.id}:${p ? p.activeAgentId : ""}`;
    }
    return `${state.nav.kind}:${state.nav.id}`;
  }
  function currentDetailScrollKey() {
    return `${currentNavContextKey()}|${state.rightView}|${state.rightView === "whole" ? state.wholeSubView : ""}`;
  }
  function captureCurrentScrolls() {
    const detailEl = document.getElementById("detail-scroll");
    if (detailEl && lastDetailScrollKey) state.scrollMemory[lastDetailScrollKey] = detailEl.scrollTop;
    const stageEl = document.getElementById("puzzle-stage");
    if (stageEl && lastBoardScrollKey) state.boardScrollMemory[lastBoardScrollKey] = stageEl.scrollTop;
  }
  function restoreBoardScroll() {
    const stageEl = document.getElementById("puzzle-stage");
    const boardKey = currentNavContextKey();
    const top = state.boardScrollMemory[boardKey] || 0;
    if (stageEl && stageEl.scrollTop !== top) stageEl.scrollTop = top;
    lastBoardScrollKey = boardKey;
  }

  function paintPieceSelection() {
    if (!live) return;
    const uid = state.selectedUid;
    const key = uid ? CSS.escape(uid) : null;
    for (const [region, attr, value, style] of [
      ["#jigsaw-board", "data-select-uid", key, "is-selected"],
      ["#ruler-bar", "data-select-uid", key, "active"],
      ["#lib-list", "data-lib-id", uid?.startsWith("lib:") ? CSS.escape(uid.slice(4)) : null, "selected-lib"],
      ["#detail-scroll", "data-folio-uid", key, "is-selected"],
    ]) {
      const panel = document.querySelector(region);
      const selected = value ? panel?.querySelector(`[${attr}="${value}"]`) : null;
      const previous = panel?.querySelector(`.${style}[${attr}]`);
      if (previous === selected) continue;
      previous?.classList.remove(style);
      selected?.classList.add(style);
    }
  }

  function selectPiece(uid, view) {
    captureCurrentScrolls();
    const viewChanged = state.rightView !== view;
    if (state.selectedUid === uid && !viewChanged) return;
    state.selectedUid = uid;
    state.rightView = view;
    tone("tick");
    if (!live) return renderAll(false);
    if (view !== "whole" || viewChanged) renderDetailPane();
    paintPieceSelection();
  }

  /* ==================== 6. 全量渲染 ==================== */
  function renderAll(persist = true) {
    clearTimeout(editorPaintTimer);
    if (persist) {
      assignments = null;
      live?.changed();
    }
    captureCurrentScrolls();
    ensureSelection();
    renderSidebar();
    renderTopbar();
    renderLibrary();
    renderPuzzleBoard();
    renderDetailPane();
    if (live) refreshCurrentContext();
    if (state.justSnappedUid) {
      const u = state.justSnappedUid;
      setTimeout(() => { if (state.justSnappedUid === u) state.justSnappedUid = null; }, 440);
    }
  }

  let editorPaintTimer;
  function editorChanged(updateEditor, composing = false) {
    if (!live) {
      updateEditor();
      renderSidebar(); renderTopbar(); renderLibrary(); renderPuzzleBoard();
      return;
    }
    live.changed(true, composing);
    clearTimeout(editorPaintTimer);
    if (composing) return;
    editorPaintTimer = setTimeout(() => {
      updateEditor();
      scheduleContextPaint(EDITOR_PAINT);
    }, 350);
  }

  function bindTextInput(input, update) {
    if (!input) return;
    input.addEventListener("input", update);
    input.addEventListener("compositionend", update);
  }

  let pointerDown = false;
  const NAV_PAINT = 1;
  const TOP_PAINT = 2;
  const LIB_PAINT = 4;
  const BOARD_PAINT = 8;
  const DETAIL_PAINT = 16;
  const EDITOR_PAINT = LIB_PAINT | BOARD_PAINT;
  const CONTEXT_PAINT = NAV_PAINT | TOP_PAINT | BOARD_PAINT | DETAIL_PAINT;
  let deferredPaint = 0;
  let framePaint;
  const scheduleContextPaint = (scopes = CONTEXT_PAINT) => {
    deferredPaint |= scopes;
    if (pointerDown || framePaint) return;
    framePaint = requestAnimationFrame(() => {
      framePaint = 0;
      if (pointerDown || document.body.classList.contains("dragging")) return;
      const scopes = deferredPaint;
      deferredPaint = 0;
      captureCurrentScrolls();
      if (scopes & NAV_PAINT) renderSidebar();
      if (scopes & TOP_PAINT) renderTopbar();
      if (scopes & LIB_PAINT) renderLibrary();
      if (scopes & BOARD_PAINT) renderPuzzleBoard();
      if (scopes & DETAIL_PAINT && !document.activeElement?.matches("#detail-scroll textarea, #detail-scroll input, #detail-scroll select")) {
        renderDetailPane();
      }
    });
  };
  document.getElementById("app-layout").addEventListener("pointerdown", () => { pointerDown = true; }, true);
  const releasePointer = () => {
    pointerDown = false;
    if (deferredPaint) scheduleContextPaint(0);
  };
  window.addEventListener("pointerup", releasePointer);
  window.addEventListener("pointercancel", releasePointer);
  window.addEventListener("blur", releasePointer);

  function renderSidebar() {
    const nav = document.getElementById("nav-scroll");
    const globalCount = state.globalItems.filter((i) => i.enabled).length;
    const agents = visibleAgentConfigs(state);
    const anyAgentDirty = agents.some((a) => isKeyDirty(agentKey(a.id)));
    const pending = live ? pendingImports().length : 0;

    const agentsHtml = agents.map((cfg) => {
      const active = state.nav.kind === "agent" && state.nav.id === cfg.id;
      const dirty = isKeyDirty(agentKey(cfg.id));
      const cnt = state.agentStates[cfg.id].items.filter((i) => i.enabled).length;
      const imports = live ? Object.values(state.importedSources || {}).filter(source => source.agents.includes(cfg.id)).length : 0;
      const status = live && !cfg.enabled ? "组合未启用" : live && !live.targets[agentKey(cfg.id)] ?
        (imports ? `已导入 ${imports}` : "待设置文件") : cnt || !live ? `+${cnt}` : "";
      return `
        <button type="button" class="nav-item ${active ? "active" : ""}" data-nav="agent:${cfg.id}">
          <span class="nav-item-main">
            <span class="nav-swatch" style="background:var(--c-agent)"></span>
            <span class="nav-label">${esc(cfg.name)}</span>
          </span>
          <span class="nav-right">${dirty ? `<span class="dirty-dot" title="待同步写盘"></span>` : ""}<span>${status}</span></span>
        </button>
      `;
    }).join("");

    const projsHtml = Object.values(state.projects).map((p) => {
      const active = state.nav.kind === "project" && state.nav.id === p.id;
      const dirty = isProjectDirty(p.id);
      return `
        <button type="button" class="nav-item ${active ? "active" : ""}" data-nav="project:${p.id}">
          <span class="nav-item-main">
            <span class="nav-swatch" style="background:var(--c-project)"></span>
            <span class="nav-label">${esc(p.name)}</span>
          </span>
          <span class="nav-right">${dirty ? `<span class="dirty-dot" title="待同步写盘"></span>` : ""}<span>${p.enabledAgents.length} 端</span></span>
        </button>
      `;
    }).join("");

    paintHtml(nav, `
      <div>
        <div class="nav-group-head"><span>全局</span><span>所有 Agent 继承</span></div>
        <div class="nav-list">
          <button type="button" class="nav-item ${state.nav.kind === "global" ? "active" : ""}" data-nav="global:root">
            <span class="nav-item-main">
              <span class="nav-swatch" style="background:var(--c-global)"></span>
              <span class="nav-label">全局通用基线</span>
            </span>
            <span class="nav-right">${anyAgentDirty ? `<span class="dirty-dot"></span>` : ""}<span>${globalCount || !live ? `${globalCount} 块` : state.globalItems.length ? "均已停用" : ""}</span></span>
          </button>
        </div>
      </div>

      <div>
        <div class="nav-group-head">
          <span>AGENT</span>
          <button type="button" class="nav-group-action" id="btn-manage-agents" title="${live ? "管理和添加 Agent" : "启用更多 Agent 或自定义新 Agent 与文件路径"}">${live ? "管理" : "+ 自定义"}</button>
        </div>
        <div class="nav-list">${agentsHtml}
          ${pending ? `<button type="button" id="btn-pending-imports" class="nav-item"><span>待归属</span><span class="nav-right">${pending}</span></button>` : ""}
        </div>
      </div>

      <div>
        <div class="nav-group-head"><span>我的项目</span><span>仓库私有</span></div>
        <div class="nav-list">${projsHtml}</div>
        <button type="button" class="nav-new-proj" id="btn-nav-new-proj">${live ? "+ 登记项目" : "+ 新建项目"}</button>
      </div>
    `);
  }

  function renderTopbar() {
    const head = document.getElementById("context-head");
    const wBtn = document.getElementById("btn-write");
    document.getElementById("btn-export").hidden = !live?.ready || live.recovery;
    const dirtyKeys = allPhysicalKeys(state).filter((k) => isKeyDirty(k));
    wBtn.removeAttribute("title");

    const batchBtn = document.getElementById("btn-batch");
    batchBtn.hidden = dirtyKeys.length === 0 || (state.nav.kind !== "global" && dirtyKeys.length === 1 && dirtyKeys[0] === currentPhysicalKey(state));
    document.getElementById("batch-label").textContent = `待同步 ${dirtyKeys.length} 处`;

    if (state.nav.kind === "global") {
      const agents = activeAgentConfigs(state);
      paintHtml(head, `
        <span class="context-title">全局通用基线</span>
        <span class="context-meta">${live ? "全局拼图可由已启用的 Agent 继承" : `自动被全部 ${agents.length} 个已启用 Agent 继承 · 改完后可一键同步`}</span>
      `);
      const dirtyAgents = agents.filter((a) => isKeyDirty(agentKey(a.id)));
      wBtn.className = "btn btn-stamp";
      wBtn.disabled = live ? !live.ready || live.recovery : !dirtyAgents.length;
      wBtn.textContent = live ? live.ready ? "保存到本地" : "正在载入" :
        dirtyAgents.length ? `同步到 ${dirtyAgents.length} 个 Agent` : "各 Agent 已同步";
      const snapshots = (live?.counts?.global || 0) + (live?.counts?.workspace || 0);
      document.getElementById("snap-num").textContent = live ? !live.ready ? "" : snapshots ? `(${snapshots})` : "无记录" : `(${state.globalSnaps.length}/${state.workspaceSnaps.length})`;
      paintHtml(document.getElementById("vernier-track"), "");
      document.getElementById("foot-left").textContent = live ? "本地工作区" : `GLOBAL BASELINE · ${agents.length} AGENTS ENABLED`;
      return;
    }

    const key = currentPhysicalKey(state);
    const compiled = compileByKey(state, key);
    const dirty = isKeyDirty(key);
    const hasConflict = live ? live.contexts[key]?.error?.code === "EXTERNAL_MODIFIED" : Boolean(state.extConflict[key]);
    const hasBadMarker = live ? live.contexts[key]?.error?.code === "MARKER_CORRUPTED" : state.nav.kind === "agent" && state.agentStates[state.nav.id].markerCorrupted;
    const target = live?.targets[key];
    const nativePath = !target && state.nav.kind === "agent" && live?.contexts[key]?.nativeSourcePath;
    const path = displayPathHtml(target?.path || nativePath || compiled.path);
    const pathLabel = live && !target ? nativePath ? "已识别本地规则 · " : "默认路径 · " : "";
    const sharedWith = target?.readers.length ? [target.owner, ...target.readers]
      .filter(binding => binding !== key).map(binding => state.agentConfigs[binding.split(":").at(-1)]?.name)
      .filter(Boolean).join("、") : "";
    const modelAgent = key.split(":").at(-1);
    const modelButton = live ?
      `<button type="button" class="btn btn-xs model-context" data-edit-model="${modelAgent}" title="选填，仅用于匹配模型专用补丁">${esc(patchPanel.modelText(state.modelPatches.models[modelAgent]))}</button>` : "";

    if (state.nav.kind === "agent") {
      const cfg = state.agentConfigs[state.nav.id];
      paintHtml(head, `
        <span class="context-title">${esc(cfg.name)}</span>${modelButton}
        ${live && cfg.custom ? `<button type="button" class="btn btn-xs" data-edit-agent="${cfg.id}">设置</button>` : ""}
        ${live && !target && !live.contexts[key]?.sharedGeminiAvailable && cfg.enabled ? `<button type="button" class="btn btn-xs" data-rule-target="${cfg.id}">规则文件设置</button>` : ""}
        <span class="context-meta" title="${path}">${pathLabel}${path || "待选择目录"}${sharedWith ? ` · 与 ${esc(sharedWith)} 共用` : ""} · ${cfg.eol}${hasConflict ? " · 外部冲突" : ""}${hasBadMarker ? " · 旧版标记残缺" : ""}</span>
      `);
    } else {
      const p = state.projects[state.nav.id];
      const pills = p.enabledAgents.filter((aid) => state.agentConfigs[aid]).map((aid) => {
        const d = isKeyDirty(projKey(p.id, aid));
        return `<button type="button" class="${aid === p.activeAgentId ? "active" : ""}" data-switch-proj-agent="${aid}">${esc(state.agentConfigs[aid].name)}${d ? `<span class="dirty-dot"></span>` : ""}</button>`;
      }).join("");
      paintHtml(head, `
        <span class="context-title">${esc(p.name)}</span>${modelButton}
        <div class="agent-pills">${pills}</div>
        <button type="button" class="btn btn-xs" id="btn-proj-settings">设置</button>
        <span class="context-meta" title="${path}">${pathLabel}${path || "待选择目录"} · ${p.eol}${hasConflict ? " · 外部冲突" : ""}</span>
      `);
    }

    wBtn.className = "btn " + ((hasConflict || hasBadMarker) ? "btn-danger" : "btn-stamp");
    if (live) {
      wBtn.disabled = !live.ready || live.recovery;
      wBtn.textContent = "保存到本地";
      wBtn.title = hasConflict ? "处理外部冲突" : hasBadMarker ? "修复标记" : target?.writeAvailable || live.contexts[key]?.sharedGeminiAvailable ?
        "审阅差异后写入本地规则文件" : "查看可用的本地保存方式";
    }
    else if (hasBadMarker) { wBtn.disabled = false; wBtn.textContent = "标记残缺 · 修复"; }
    else if (hasConflict) { wBtn.disabled = false; wBtn.textContent = "处理外部冲突"; }
    else if (dirty) {
      wBtn.disabled = false;
      const delta = compiled.fileBytes - byteLen(state.disk[key] || "");
      wBtn.textContent = `写入磁盘 (${delta >= 0 ? "+" : ""}${delta} B)`;
    }
    else { wBtn.disabled = true; wBtn.textContent = "已同步"; }

    const fSnaps = live ? (live.targets[key]?.snapshotCount || 0) : (state.fileSnaps[key] || []).length;
    const snapshots = fSnaps + (live?.counts?.global || 0) + (live?.counts?.workspace || 0);
    document.getElementById("snap-num").textContent = live ? snapshots ? `(${snapshots})` : "无记录" : `(${fSnaps}/${state.workspaceSnaps.length})`;

    const total = Math.max(1, compiled.limitBytes || 0, compiled.effectiveBytes);
    paintHtml(document.getElementById("vernier-track"), compiled.segs.map((seg) => {
      const pct = (byteLen(seg.text) / total) * 100;
      const col = (LAYER_STYLE[seg.layer] || LAYER_STYLE.global).swatch;
      return `<span class="vernier-seg" style="width:${pct.toFixed(2)}%;background:${col};"></span>`;
    }).join(""));

    document.getElementById("foot-left").textContent = live ?
      live.targets[key] ? "本地工作区 · 规则目标已登记" : "本地工作区 · 规则目标待登记" :
      `RUST LOCAL ENGINE 127.0.0.1 · SHA ${state.diskHash[key] || "new"}`;
  }

  function renderLibrary() {
    const own = currentOwnItems();
    const usedIds = new Set(own.map((i) => i.pieceId).filter(Boolean));
    if (state.nav.kind === "agent") state.globalItems.forEach((gi) => usedIds.add(gi.pieceId));

    const q = state.search.trim().toLowerCase();
    const pieces = Object.values(state.pieces);
    document.getElementById("btn-import-local").hidden = !live?.ready || live.recovery || !pieces.length;
    const list = pieces.filter((p) => {
      if (state.layerFilter !== "all" && p.layer !== state.layerFilter) return false;
      if (q) {
        const metrics = pieceStats(p);
        const tags = pieceAssignedSummary(p.id).join(" ");
        if (metrics.searchTitle !== p.title || metrics.searchTags !== tags || !metrics.searchText) {
          metrics.searchTitle = p.title;
          metrics.searchTags = tags;
          metrics.searchText = `${p.title} ${p.body} ${tags}`.toLowerCase();
        }
        if (!metrics.searchText.includes(q)) return false;
      }
      return true;
    });
    document.getElementById("lib-count").textContent = list.length || !live ? String(list.length) : "";

    const el = document.getElementById("lib-list");
    if (!list.length) {
      paintHtml(el, `<div class="library-empty">${!live || pieces.length ? "无匹配的提示词拼图" : live.ready ?
        '<p>拼图库还没有提示词。</p><div class="library-empty-actions"><button type="button" class="btn btn-xs btn-stamp" data-import-local>导入本机规则</button><button type="button" class="btn btn-xs btn-outline" data-create-piece>创建第一块拼图</button></div>' :
        ""}</div>`);
      return;
    }
    paintHtml(el, list.map((p) => {
      const sty = LAYER_STYLE[p.layer] || LAYER_STYLE.global;
      const used = usedIds.has(p.id);
      const tags = pieceAssignedSummary(p.id);
      const tagStr = tags.length ? tags.slice(0, 2).join(" · ") + (tags.length > 2 ? ` +${tags.length - 2}` : "") : `${sty.zh} · 待装配`;
      const { summary, bytes } = pieceStats(p);
      const isSelLib = !live && state.selectedUid === "lib:" + p.id;
      return `
        <div class="lib-row ${used ? "used" : ""} ${isSelLib ? "selected-lib" : ""}" style="--mat-color:${sty.swatch}" data-lib-id="${p.id}">
          <div class="lib-row-top">
            <span class="lib-row-title">${esc(p.title)}</span>
            <button type="button" class="btn btn-xs ${used ? "" : "btn-outline"}" data-add-lib="${p.id}" ${used ? "disabled" : ""}>${used ? "已在板" : "+ 拼入"}</button>
          </div>
          <div class="lib-row-sum">${esc(summary)}</div>
          <div class="lib-row-foot">
            <span class="lib-row-tag" title="${esc(tags.join("、"))}">${esc(tagStr)}</span>
            <span style="flex:none;">${fmtBytes(bytes)}</span>
          </div>
        </div>
      `;
    }).join(""));
    paintPieceSelection();
  }

  /* ==================== 7. 渲染真·凹凸零缝咬合拼图块 ==================== */
  function renderJigsawPiece(opts) {
    const sty = LAYER_STYLE[opts.layer] || LAYER_STYLE.global;
    const isSel = !live && state.selectedUid === opts.uid;
    const isSnap = state.justSnappedUid === opts.uid;
    const topPath = buildJigsawPath(opts.hasTopSocket, opts.hasBottomTab, 0);
    const edgePath = buildJigsawPath(opts.hasTopSocket, opts.hasBottomTab, 4);
    const gradId = `jg-${opts.uid.replace(/[^a-zA-Z0-9_-]/g, "_")}`;

    const switchTitle = live ?
      opts.imported ? "切换工作台组合。本地原文件由 Agent 独立读取。" : "切换工作台组合。写入前可审阅差异。" :
      opts.enabled ? "点击临时停用（暂不写入最终 .md，保留在列表随时可恢复）" : "点击恢复生效并重新写入";
    const controls = opts.locked ? `<span class="brass-stud" title="锁定只读保护"></span>`
      : opts.inheritedReadonly ? `<span class="piece-badge" style="font-size:10px;opacity:0.85;">继承</span>`
      : `
        <div class="piece-ctrl">
          ${opts.canMove ? `<button type="button" class="piece-mini-btn" data-up="${opts.uid}" ${opts.isFirstOwn ? "disabled" : ""} title="上移">↑</button>
          <button type="button" class="piece-mini-btn" data-dn="${opts.uid}" ${opts.isLastOwn ? "disabled" : ""} title="下移">↓</button>` : ""}
          <button type="button" class="piece-state-btn" role="switch" aria-checked="${opts.enabled ? "true" : "false"}" data-tog="${opts.uid}" title="${switchTitle}">${opts.enabled ? live ? "已启用" : "生效" : "已停用"}</button>
          ${opts.canDelete ? `<button type="button" class="piece-mini-btn" data-del="${opts.uid}" title="移出（也可直接拖出左侧板外删除）">×</button>` : ""}
        </div>
      `;

    // 无论生效还是停用，整条拼图板始终严丝合缝凹凸咬合（绝不断开错位）
    const wrapClass = [
      "jigsaw-item-wrap",
      opts.isFirstOverall ? "" : "interlocked"
    ].filter(Boolean).join(" ");

    const pieceClass = [
      "jigsaw-piece",
      !opts.hasTopSocket ? "flat-top" : "",
      opts.draggable ? "is-draggable" : "",
      isSel ? "is-selected" : "",
      isSnap ? "just-snapped" : "",
      opts.detached ? "is-disabled" : "",
      opts.paused ? "is-paused" : "",
      opts.locked ? "locked" : "",
      opts.inheritedReadonly ? "is-inherited" : ""
    ].filter(Boolean).join(" ");

    // 自上而下越靠上的拼图 z-index 越高，这样上块的实体底凸耳自然压入并严丝合缝嵌在下块顶凹槽的阴影中！
    const zVal = Math.max(1, 30 - (opts.stackPos || 0));
    const isActive = opts.enabled && !opts.paused;
    const badgeText = opts.detached ? `${opts.badge} · 已停用，暂不写入` : opts.badge;

    return `
      <div class="${wrapClass}" ${opts.slotIdx != null ? `data-slot-idx="${opts.slotIdx}"` : ""} data-uid="${opts.uid}" data-active="${isActive ? "1" : "0"}" style="z-index:${zVal};">
        <div class="${pieceClass}" data-select-uid="${opts.uid}" data-top="${opts.hasTopSocket ? 1 : 0}" data-bottom="${opts.hasBottomTab ? 1 : 0}" ${opts.draggable ? `data-drag="${opts.uid}"` : ""} title="${opts.draggable ? "按住拼图任意空白处可上下拖拽重排，向左拖出板外即可拆下" : "点击在右侧查看完整正文"}">
          <svg class="piece-svg" viewBox="0 0 400 132" preserveAspectRatio="none" aria-hidden="true">
            <defs>
              <linearGradient id="${gradId}" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stop-color="#ffffff" stop-opacity="0.11" />
                <stop offset="100%" stop-color="#000000" stop-opacity="0.1" />
              </linearGradient>
            </defs>
            <!-- 底部 4px 立体实体厚棱 -->
            <path data-role="edge" d="${edgePath}" fill="${sty.edge}" />
            <!-- 主实体拼图面 -->
            <path data-role="face" d="${topPath}" fill="${sty.face}" />
            <path data-role="grad" d="${topPath}" fill="url(#${gradId})" />
            <!-- 激光切割拼缝极细描边 / 选中时沿拼图凹凸弧线发朱砂亮边 -->
            <path data-role="stroke" d="${topPath}" fill="none"
                  stroke="${isSel ? "var(--vermilion)" : "rgba(255,255,255,0.22)"}"
                  stroke-width="${isSel ? "3" : "1.1"}"
                  stroke-linejoin="round" />
          </svg>
          <div class="piece-content">
            <div class="piece-top">
              <div class="piece-drag-zone">
                <span class="piece-num">${opts.numStr}</span>
                <span class="piece-title">${esc(opts.title)}</span>
              </div>
              ${controls}
            </div>
            <div class="piece-summary">${esc(opts.summary)}</div>
            <div class="piece-foot">
              <span class="piece-badge" title="${esc(badgeText)}">${esc(badgeText)}</span>
              <span class="piece-size">${fmtBytes(opts.bytes)}</span>
            </div>
          </div>
        </div>
      </div>
    `;
  }

  function renderPuzzleBoard() {
    const board = document.getElementById("jigsaw-board");
    const pauseBtn = document.getElementById("btn-pause");
    const privBtn = document.getElementById("btn-add-priv");
    const rulerLeft = document.getElementById("ruler-left-slot");

    /* 场景 1：全局层 */
    if (state.nav.kind === "global") {
      pauseBtn.hidden = true;
      privBtn.hidden = true;
      const items = state.globalItems;
      const onCnt = items.filter((i) => i.enabled).length;
      document.getElementById("board-count").textContent = live && !items.length ? "待装配" : `${onCnt} / ${items.length} 块全局拼图`;
      paintHtml(rulerLeft, live && !items.length ? "" : "自上而下凹凸咬合 · 拖入吸合、向左侧拖出即删");
      const totalBytes = items.reduce((a, it) => a + (it.enabled ? pieceStats(state.pieces[it.pieceId]).bytes : 0), 0);
      document.getElementById("ruler-bytes").innerHTML = live && !items.length ? "" : `<strong>${fmtBytes(totalBytes)}</strong> · ${activeAgentConfigs(state).length} 个 Agent 继承`;
      paintHtml(document.getElementById("ruler-bar"), items.filter((i) => i.enabled).map((it) => {
        const p = state.pieces[it.pieceId];
        const pct = totalBytes ? (pieceStats(p).bytes / totalBytes) * 100 : 0;
        return `<div class="ruler-seg ${!live && state.selectedUid === it.uid ? "active" : ""}" style="width:${pct.toFixed(1)}%;background:var(--c-global);" data-select-uid="${it.uid}"></div>`;
      }).join(""));

      let h = `<div id="puzzle-sortable">`;
      if (!items.length) {
        const tip = live && !Object.keys(state.pieces).length ?
          "导入本机已有规则，或创建第一块提示词。要写入规则文件，请先在对应的 Agent 页面登记规则目录。" :
          "从左侧拖入提示词拼图即可成为全局基线";
        if (!live || live.ready) h += `<div class="board-empty-tip" style="border:1.5px dashed var(--hairline-strong);border-radius:6px;padding:34px;text-align:center;color:var(--ink-3);">${tip}</div>`;
      } else {
        items.forEach((it, idx) => {
          const p = state.pieces[it.pieceId]; if (!p) return;
          const prevOn = idx > 0 && items[idx - 1].enabled;
          const { summary, bytes } = pieceStats(p);
          h += renderJigsawPiece({
            uid: it.uid, markerUid: it.uid, layer: p.layer, numStr: pad2(idx + 1), title: p.title, summary,
            badge: "全局基线", bytes,
            hasTopSocket: idx > 0, hasBottomTab: idx < items.length - 1,
            isFirstOverall: idx === 0, interlocked: it.enabled && prevOn,
            enabled: it.enabled, detached: !it.enabled,
            draggable: true, canMove: true, canDelete: true,
            slotIdx: idx, isFirstOwn: idx === 0, isLastOwn: idx === items.length - 1, stackPos: idx
          });
        });
      }
      h += `</div>`;
      const changed = paintHtml(board, h);
      if (live && changed) watchJigsawOutlines(board);
      paintPieceSelection();
      if (changed || currentNavContextKey() !== lastBoardScrollKey) restoreBoardScroll();
      return;
    }

    pauseBtn.hidden = false;
    privBtn.hidden = false;
    const key = currentPhysicalKey(state);
    const compiled = compileByKey(state, key);
    const own = currentOwnItems();
    const isPaused = state.nav.kind === "agent" ? state.agentStates[state.nav.id].paused : state.projects[state.nav.id].paused;
    pauseBtn.textContent = isPaused ? "恢复注入" : "暂停注入";
    pauseBtn.className = "btn btn-xs " + (isPaused ? "btn-danger" : "");

    // 拼装整条自上而下的实体拼图链（统一计算上凹槽、下凸耳与严格咬合状态！）
    const chain = [];
    let seq = 1;

    if (state.nav.kind === "agent") {
      const cfg = state.agentConfigs[state.nav.id];
      const ag = state.agentStates[state.nav.id];
      paintHtml(rulerLeft, `自上而下：全局继承 + ${esc(cfg.name)} 拼图 · 拖出左侧即删`);

      state.globalItems.forEach((gi) => {
        if (!gi.enabled) return;
        const p = state.pieces[gi.pieceId]; if (!p) return;
        const muted = ag.mutedGlobalPieceIds.includes(gi.pieceId);
        const gate = pieceGate(key, gi.uid, "global");
        chain.push({
          uid: "inh:" + gi.pieceId, markerUid: gi.uid, layer: "global", numStr: pad2(seq++), title: p.title, summary: pieceStats(p).summary,
          badge: gate.badge || (ag.paused ? "组合已暂停" : "继承自全局"), bytes: pieceStats(p).bytes,
          enabled: !muted, detached: muted, paused: ag.paused || gate.excluded,
          imported: Boolean(state.importedSources?.[p.id]),
          draggable: false, canMove: false, canDelete: false, ownList: false
        });
      });

      own.forEach((it, idx) => {
        const isPriv = Boolean(it.priv);
        const p = isPriv ? it.priv : state.pieces[it.pieceId]; if (!p) return;
        const tags = isPriv ? [] : pieceAssignedSummary(p.id);
        const gate = pieceGate(key, it.uid, "agent");
        const imported = Boolean(!isPriv && state.importedSources?.[p.id]);
        chain.push({
          uid: it.uid, markerUid: it.uid, layer: isPriv ? "agent" : p.layer, numStr: pad2(seq++), title: p.title, summary: pieceStats(p).summary,
          badge: gate.badge || (ag.paused ? "组合已暂停" : !it.enabled && imported ? "已导入 · 来源保留" :
            isPriv ? `${cfg.name} · 私有` : tags.length > 1 ? `共用 · ${tags.length} 处` : cfg.name),
          bytes: pieceStats(p).bytes,
          enabled: it.enabled, detached: !it.enabled, paused: ag.paused || gate.excluded, imported,
          draggable: true, canMove: true, canDelete: true,
          slotIdx: idx, isFirstOwn: idx === 0, isLastOwn: idx === own.length - 1, ownList: true
        });
      });
    } else {
      // 项目视图：支持开关「叠加显示全局与所选 Agent 拼图」查看完整拼合效果！
      const proj = state.projects[state.nav.id];
      const cfg = state.agentConfigs[proj.activeAgentId];
      paintHtml(rulerLeft, `
        <label class="overlay-toggle" title="勾选后在拼图板顶部叠加显示全局与当前所选 Agent 的提示词拼图，切换顶栏 Agent 可实时看整体效果">
          <input type="checkbox" id="chk-board-overlay" ${state.showInheritedInProjectBoard ? "checked" : ""}>
          叠加显示全局与 ${esc(cfg.name)} 拼图
        </label>
      `);

      if (state.showInheritedInProjectBoard) {
        const inherited = live?.contexts[key]?.preview && !live.dirty ?
          compositionSegments(compiled).filter(m => m.inherited) : compileByKey(state, agentKey(proj.activeAgentId)).managed;
        inherited.forEach((m) => {
          chain.push({
            uid: m.uid.startsWith("proj-inh:") ? m.uid : `proj-inh:${proj.activeAgentId}:${m.pieceId || m.uid}`,
            markerUid: m.markerUid || m.uid,
            pieceId: m.pieceId,
            layer: m.layer, numStr: pad2(seq++), title: m.title, summary: summarize(m.text),
            badge: m.source === "global" || m.layer === "global" ? "继承 · 全局" : `继承 · ${cfg.name}`,
            bytes: byteLen(m.text),
            enabled: true, inheritedReadonly: true, ownList: false
          });
        });
      }

      if (cfg.projectMode === "dir-frontmatter") {
        const fm = proj.frontmatterByAgent[proj.activeAgentId] || cfg.defaultFm || "";
        chain.push({
          uid: "__fm__", layer: "fm", numStr: pad2(seq++), title: "YAML Frontmatter（头锁保护）",
          summary: summarize(fm.replace(/---/g, "")), badge: "头锁 · FM", bytes: byteLen(fm),
          locked: true, enabled: true, ownList: false
        });
      } else if (cfg.baseFile && proj.baseContentByFile[cfg.baseFile]) {
        const baseText = proj.baseContentByFile[cfg.baseFile];
        const buid = cfg.projectMode === "replace-override" ? "__base__" : "__base_ref__";
        chain.push({
          uid: buid, layer: "base", numStr: pad2(seq++),
          title: cfg.projectMode === "replace-override" ? `原文件基础层 · 并入 ${cfg.baseFile}` : `同目录原件 · 叠加 ${cfg.baseFile}`,
          summary: summarize(baseText), badge: "原件只读保留", bytes: byteLen(baseText),
          locked: true, enabled: true, ownList: false
        });
      }

      own.forEach((it, idx) => {
        const isPriv = Boolean(it.priv);
        const p = isPriv ? it.priv : state.pieces[it.pieceId]; if (!p) return;
        const gate = pieceGate(key, it.uid, "project");
        chain.push({
          uid: it.uid, markerUid: it.uid, layer: isPriv ? "project" : p.layer, numStr: pad2(seq++), title: p.title, summary: pieceStats(p).summary,
          badge: gate.badge || (proj.paused ? "组合已暂停" : isPriv ? "项目 · 私有" : proj.name),
          bytes: pieceStats(p).bytes,
          enabled: it.enabled, detached: !it.enabled, paused: proj.paused || gate.excluded,
          imported: Boolean(!isPriv && state.importedSources?.[p.id]),
          draggable: true, canMove: true, canDelete: true,
          slotIdx: idx, isFirstOwn: idx === 0, isLastOwn: idx === own.length - 1, ownList: true
        });
      });
    }

    // 字节刻度尺（若项目板开启了叠加显示，同时展示总有效体积与本文件体积）
    const totalShownBytes = chain.reduce((acc, c) => acc + (c.enabled && !c.paused ? c.bytes : 0), 0);
    const used = compiled.budgetUsedBytes ?? compiled.effectiveBytes;
    const over = compiled.limitBytes > 0 && used > compiled.limitBytes;
    const activePieces = chain.filter(c => c.enabled && !c.paused).length;
    document.getElementById("board-count").textContent = isPaused ? "已暂停注入" :
      live && !activePieces ? chain.length ? "暂无生效拼图" : "待装配" : `${activePieces} 块咬合`;
    const budgetText = !compiled.limitBytes ? "" : (used === compiled.effectiveBytes ? " / " : " · 项目规则 " + fmtBytes(used) + " / ") + fmtBytes(compiled.limitBytes);
    document.getElementById("ruler-bytes").innerHTML = live && (!activePieces || !live.contexts[key]?.preview || live.dirty) ? "" :
      `<strong style="color:${over ? "var(--danger)" : "var(--ink)"}">${fmtBytes(compiled.effectiveBytes)}</strong>${budgetText}${over ? " 超限" : ""}`;
    const maxB = Math.max(1, compiled.limitBytes || 0, totalShownBytes, compiled.effectiveBytes);
    paintHtml(document.getElementById("ruler-bar"), chain.filter((c) => c.enabled && !c.paused).map((c) => {
      const pct = (c.bytes / maxB) * 100;
      const col = (LAYER_STYLE[c.layer] || LAYER_STYLE.global).swatch;
      return `<div class="ruler-seg ${!live && state.selectedUid === c.uid ? "active" : ""}" style="width:${pct.toFixed(2)}%;background:${col};" data-select-uid="${c.uid}" title="${esc(c.title)} · ${fmtBytes(c.bytes)}"></div>`;
    }).join(""));

    // 渲染完整拼图链（自动切分只读/继承段与可拖拽段，保持无缝咬合）
    let h = "";
    if (state.nav.kind === "agent") {
      const ag = state.agentStates[state.nav.id];
      if (ag.outerPrefix) h += `<div class="outer-note"><span>顶部区块外手写内容 · 原样保留</span><span>${fmtBytes(byteLen(ag.outerPrefix))}</span></div>`;
      h += `<div class="marker-cap">规则组合开始</div>`;
    }
    if (state.nav.kind === "project" && state.projects[state.nav.id].pendingBaseUpdate) {
      h += `<div class="base-update-strip"><span>检测到 git pull 更新了仓库原 AGENTS.md</span><button type="button" class="btn btn-xs btn-stamp" id="btn-sync-base">并入最新原文</button></div>`;
    }

    const prefixItems = chain.filter((c) => !c.ownList);
    const ownRendered = chain.filter((c) => c.ownList);
    const totalLen = chain.length;

    let pos = 0;
    prefixItems.forEach((c) => {
      const prevActive = pos > 0 && chain[pos - 1].enabled && !chain[pos - 1].paused;
      const curActive = c.enabled && !c.paused;
      h += renderJigsawPiece({
        ...c,
        hasTopSocket: pos > 0,
        hasBottomTab: pos < totalLen - 1,
        isFirstOverall: pos === 0,
        interlocked: curActive && prevActive,
        stackPos: pos
      });
      pos++;
    });

    h += `<div id="puzzle-sortable">`;
    if (!ownRendered.length) {
      h += `<div class="board-empty-tip" style="border:1.5px dashed var(--hairline-strong);border-radius:8px;padding:28px 16px;text-align:center;color:var(--ink-3);font-size:12px;margin-top:${prefixItems.length ? "10px" : "0"};">从左栏拖入提示词拼图即可与上方咬合，或点「+ 私有拼图」</div>`;
    } else {
      ownRendered.forEach((c) => {
        const prevActive = pos > 0 && chain[pos - 1].enabled && !chain[pos - 1].paused;
        const curActive = c.enabled && !c.paused;
        h += renderJigsawPiece({
          ...c,
          hasTopSocket: pos > 0,
          hasBottomTab: pos < totalLen - 1,
          isFirstOverall: pos === 0,
          interlocked: curActive && prevActive,
          stackPos: pos
        });
        pos++;
      });
    }
    h += `</div>`;

    if (state.nav.kind === "agent") {
      const ag = state.agentStates[state.nav.id];
      h += `<div class="marker-cap" style="margin-top:8px;">规则组合结束</div>`;
      if (ag.outerSuffix) h += `<div class="outer-note"><span>底部区块外手写内容 · 原样保留</span><span>${fmtBytes(byteLen(ag.outerSuffix))}</span></div>`;
    }

    const changed = paintHtml(board, h);
    if (live && changed) watchJigsawOutlines(board);
    paintPieceSelection();
    if (changed || currentNavContextKey() !== lastBoardScrollKey) restoreBoardScroll();
    const chk = document.getElementById("chk-board-overlay");
    if (chk) {
      chk.onchange = () => {
        state.showInheritedInProjectBoard = chk.checked;
        tone("tick");
        renderAll();
      };
    }
  }

  /* ==================== 8. 右栏：滚动记忆 + 当前拼图 + 整体显示原地局部展开 / 磁盘差异 ==================== */
  document.getElementById("detail-scroll").addEventListener("scroll", (e) => {
    if (lastDetailScrollKey) state.scrollMemory[lastDetailScrollKey] = e.target.scrollTop;
  }, { passive: true });
  document.getElementById("puzzle-stage").addEventListener("scroll", (e) => {
    if (lastBoardScrollKey) state.boardScrollMemory[lastBoardScrollKey] = e.target.scrollTop;
  }, { passive: true });

  function resolvePieceByUid(uid) {
    if (!uid) return { pObj: null, isPriv: false, ownItem: null, isInheritedView: false };
    if (uid.startsWith("lib:")) return { pObj: state.pieces[uid.slice(4)] || null, isPriv: false, ownItem: null, isInheritedView: false };
    if (uid.startsWith("inh:")) return { pObj: state.pieces[uid.slice(4)] || null, isPriv: false, ownItem: null, isInheritedView: true };
    if (uid.startsWith("proj-inh:")) {
      const pidPiece = uid.split(":")[2];
      return { pObj: state.pieces[pidPiece] || null, isPriv: false, ownItem: null, isInheritedView: true };
    }
    const ownItem = currentOwnItems().find((i) => i.uid === uid) || null;
    if (ownItem) {
      const isPriv = Boolean(ownItem.priv);
      return { pObj: isPriv ? ownItem.priv : (state.pieces[ownItem.pieceId] || null), isPriv, ownItem, isInheritedView: false };
    }
    return { pObj: null, isPriv: false, ownItem: null, isInheritedView: false };
  }

  function renderMultiAssignHtml(pObj, isPriv, compact = false) {
    if (isPriv) {
      return `
        <div class="assign-panel" ${compact ? 'style="padding:10px 12px;gap:7px;"' : ""}>
          <div class="assign-row">
            <div class="assign-row-head"><span>作用域：仅当前位置私有拼图</span></div>
            <div style="font-size:11.5px;color:var(--ink-2);">提升为共享拼图后，即可通过多选标签一键加入多个 Agent 或多个项目。</div>
          </div>
        </div>
      `;
    }
    const agents = visibleAgentConfigs(state);
    const projs = Object.values(state.projects);
    const inGlobal = state.globalItems.some((i) => i.pieceId === pObj.id);
    return `
      <div class="assign-panel" ${compact ? 'style="padding:10px 12px;gap:8px;"' : ""}>
        <div class="assign-row">
          <div class="assign-row-head">
            <span>在全局生效</span>
            ${compact ? "" : '<span class="assign-hint">勾选后自动被所有 Agent 继承</span>'}
          </div>
          <div class="multi-chips">
            <button type="button" class="toggle-chip ${inGlobal ? "on-accent" : ""}" data-multi-global="${pObj.id}">
              ${inGlobal ? "✓" : "+"} 全局通用基线
            </button>
          </div>
        </div>

        <div class="assign-row">
          <div class="assign-row-head">
            <span>同时加入到哪些 Agent（多选即生效）</span>
            ${compact ? "" : '<span class="assign-hint">点击标签直接共用，点「+ 自定义」可加新 Agent</span>'}
          </div>
          <div class="multi-chips">
            ${agents.map((cfg) => {
              const on = state.agentStates[cfg.id].items.some((i) => i.pieceId === pObj.id);
              return `<button type="button" class="toggle-chip ${on ? "on" : ""}" data-multi-ag="${cfg.id}" data-pid="${pObj.id}">${on ? "✓" : "+"} ${esc(cfg.name)}</button>`;
            }).join("")}
            <button type="button" class="toggle-chip add-custom" data-open-custom-agent="1">+ 自定义 Agent</button>
          </div>
        </div>

        <div class="assign-row">
          <div class="assign-row-head">
            <span>同时发送到哪些项目（多选即生效）</span>
            ${compact ? "" : '<span class="assign-hint">同一拼图可复用到任意多个本地项目</span>'}
          </div>
          <div class="multi-chips">
            ${projs.map((pr) => {
              const on = pr.items.some((i) => i.pieceId === pObj.id);
              return `<button type="button" class="toggle-chip ${on ? "on" : ""}" data-multi-pj="${pr.id}" data-pid="${pObj.id}">${on ? "✓" : "+"} ${esc(pr.name)}</button>`;
            }).join("")}
          </div>
        </div>
      </div>
    `;
  }

  function bindMultiAssignEvents(container, pObj) {
    container.querySelectorAll("[data-multi-global]").forEach((b) => {
      b.onclick = (e) => {
        e.stopPropagation();
        const pid = b.dataset.multiGlobal;
        const has = state.globalItems.some((i) => i.pieceId === pid);
        if (has) state.globalItems = state.globalItems.filter((i) => i.pieceId !== pid);
        else state.globalItems.push({ uid: "u" + (++state.seq), pieceId: pid, enabled: true });
        tone(has ? "detach" : "snap");
        toast(has ? `已从「全局通用基线」移出` : `已加入「全局通用基线」，全部 Agent 将自动继承`);
        renderAll();
      };
    });
    container.querySelectorAll("[data-multi-ag]").forEach((b) => {
      b.onclick = (e) => {
        e.stopPropagation();
        const aid = b.dataset.multiAg, pid = b.dataset.pid;
        const ag = state.agentStates[aid], cfg = state.agentConfigs[aid];
        const has = ag.items.some((i) => i.pieceId === pid);
        if (has) ag.items = ag.items.filter((i) => i.pieceId !== pid);
        else ag.items.push({ uid: "u" + (++state.seq), pieceId: pid, enabled: true });
        tone(has ? "detach" : "snap");
        toast(has ? `已从 ${cfg.name} 移除该拼图` : `已将「${pObj.title}」同步加入 ${cfg.name}`);
        renderAll();
      };
    });
    container.querySelectorAll("[data-multi-pj]").forEach((b) => {
      b.onclick = (e) => {
        e.stopPropagation();
        const projId = b.dataset.multiPj, pid = b.dataset.pid;
        const pr = state.projects[projId];
        const has = pr.items.some((i) => i.pieceId === pid);
        if (has) pr.items = pr.items.filter((i) => i.pieceId !== pid);
        else pr.items.push({ uid: "u" + (++state.seq), pieceId: pid, enabled: true });
        tone(has ? "detach" : "snap");
        toast(has ? `已从项目「${pr.name}」移除该拼图` : `已将「${pObj.title}」同步发送到项目「${pr.name}」`);
        renderAll();
      };
    });
    container.querySelectorAll("[data-open-custom-agent]").forEach((b) => {
      b.onclick = (e) => { e.stopPropagation(); openManageAgentsModal(); };
    });
  }

  function renderDetailPane() {
    captureCurrentScrolls();
    const targetScrollKey = currentDetailScrollKey();
    const finishScrollRestore = () => {
      const hostEl = document.getElementById("detail-scroll");
      lastDetailScrollKey = targetScrollKey;
      hostEl.scrollTop = state.scrollMemory[targetScrollKey] || 0;
    };

    document.querySelectorAll("#detail-tabs .detail-tab").forEach((b) => {
      b.classList.toggle("active", b.dataset.view === state.rightView);
    });
    const host = document.getElementById("detail-scroll");
    const isGlobal = state.nav.kind === "global";
    const key = currentPhysicalKey(state);
    const compiled = key ? compileByKey(state, key) : null;

    if (state.rightView === "detail") {
      const uid = state.selectedUid;
      if (!uid) {
        host.innerHTML = `<div style="padding:52px 20px;text-align:center;color:var(--ink-3);">点击中间拼图板或左栏库中的任意提示词拼图，即可在此查看正文与多选生效范围。</div>`;
        finishScrollRestore();
        return;
      }

      // 项目只读基础原件或 Frontmatter
      if (uid === "__fm__" || uid === "__base__" || uid === "__base_ref__") {
        const p = state.projects[state.nav.id];
        const cfg = state.agentConfigs[p.activeAgentId];
        const isFm = uid === "__fm__";
        const content = isFm ? (p.frontmatterByAgent[p.activeAgentId] || cfg.defaultFm) : p.baseContentByFile[cfg.baseFile];
        host.innerHTML = `
          <div class="inspector-doc">
            <div class="inspector-eyebrow">
              <span>${isFm ? "YAML FRONTMATTER 锁定保护 · 只读" : "仓库原文件保护区 · 只读"}</span>
              <span>${fmtBytes(byteLen(content))}</span>
            </div>
            <h2 style="margin:0;font-family:var(--font-serif);font-size:24px;font-weight:400;">${isFm ? "规则文件 Frontmatter 头部" : `仓库原文件 (${cfg.baseFile})`}</h2>
            <div class="explain-box">${cfg.plainDesc}</div>
            <div class="readonly-body" style="border-left-color:${isFm ? "var(--c-fm)" : "var(--c-base)"};">${esc(content)}</div>
            <div style="display:flex;justify-content:flex-end;">
              <button type="button" class="btn btn-outline" id="det-go-whole">切至「整体显示」通览全文 →</button>
            </div>
          </div>
        `;
        document.getElementById("det-go-whole").onclick = () => { captureCurrentScrolls(); state.rightView = "whole"; renderDetailPane(); };
        finishScrollRestore();
        return;
      }

      const { pObj, isPriv, ownItem, isInheritedView } = resolvePieceByUid(uid);
      if (!pObj) {
        host.innerHTML = `<div style="padding:52px 20px;text-align:center;color:var(--ink-3);">未定位到该拼图</div>`;
        finishScrollRestore();
        return;
      }

      const multiAssignHtml = renderMultiAssignHtml(pObj, isPriv, false);
      const assignedList = isPriv ? ["仅当前私有"] : pieceAssignedSummary(pObj.id);
      const source = !isPriv && state.importedSources?.[pObj.id];
      host.innerHTML = `
        <div class="inspector-doc">
          <div class="inspector-eyebrow">
            <span>${isPriv ? "私有提示词拼图" : `共享提示词拼图 · 当前用于：${esc(assignedList.join("、") || "暂未加入任何拼图板")}`}${isInheritedView ? "（继承预览中）" : ""}</span>
            <span id="det-bytes">${fmtBytes(byteLen(pObj.body))}</span>
          </div>

          <div style="display:flex;align-items:baseline;gap:12px;">
            <input type="text" class="inspector-title-input" id="det-title" value="${esc(pObj.title)}" placeholder="输入提示词拼图标题...">
            ${!isPriv ? `
              <select id="det-layer" style="border:1px solid var(--hairline-strong);border-radius:3px;background:var(--bg);padding:4px 8px;font-size:12px;flex:none;" title="仅用于颜色与库内分类，不限制多端共用">
                <option value="global" ${pObj.layer === "global" ? "selected" : ""}>色系：全局</option>
                <option value="agent" ${pObj.layer === "agent" ? "selected" : ""}>色系：Agent</option>
                <option value="project" ${pObj.layer === "project" ? "selected" : ""}>色系：项目</option>
              </select>
            ` : ""}
          </div>

          ${multiAssignHtml}
          ${source ? `<details class="import-origin"><summary>导入来源 · ${esc(importScopes(source))}</summary>
            ${source.paths.map(path => `<p class="transaction-path"><code>${displayPathHtml(path)}</code></p>`).join("")}</details>` : ""}

          <div style="display:flex;flex-direction:column;gap:5px;">
            <label style="font-size:11.5px;font-weight:600;color:var(--ink-2);display:flex;justify-content:space-between;">
              <span>${live ? "Markdown 正文（自动保存草稿，写入前审阅）" : "Markdown 正文（实时保存并同步所有已勾选目标）"}</span>
              <span style="font-weight:400;color:var(--ink-3);">支持标准 Markdown</span>
            </label>
            <textarea class="big-editor" id="det-body" spellcheck="false">${esc(pObj.body)}</textarea>
          </div>

          <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
            <div style="display:flex;gap:6px;">
              ${isPriv ? `<button type="button" class="btn btn-outline" id="det-promote">提升为共享拼图</button>` : (!state.modelPatches?.patches[pObj.id] ? `<button type="button" class="btn" id="det-del-lib" style="color:var(--danger);">彻底删除拼图</button>` : "")}
              ${live && !isPriv ? `<button type="button" class="btn" id="det-model-patch">${state.modelPatches.patches[pObj.id] ? "编辑模型匹配" : "设为模型补丁"}</button>` : ""}
              ${live ? '<button type="button" class="btn" id="det-split">拆分</button>' : ""}
              ${ownItem ? `<button type="button" class="btn" id="det-mute" title="停用后暂不写入 .md 文件，仍保留在当前列表随时恢复">${ownItem.enabled ? "暂不生效（停用）" : "恢复生效"}</button>` : ""}
            </div>
            <button type="button" class="btn btn-outline" id="det-go-whole">切至「整体显示」通览全文 →</button>
          </div>
        </div>
      `;

      const bytes = document.getElementById("det-bytes");
      const sync = e => editorChanged(() => {
        bytes.textContent = fmtBytes(pieceStats(pObj).bytes);
      }, e.isComposing);
      bindTextInput(document.getElementById("det-title"), e => { pObj.title = e.target.value || "未命名拼图"; sync(e); });
      bindTextInput(document.getElementById("det-body"), e => { pObj.body = e.target.value; sync(e); });
      const lSel = document.getElementById("det-layer");
      if (lSel) lSel.onchange = (e) => { pObj.layer = e.target.value; renderAll(); };

      bindMultiAssignEvents(host, pObj);
      const patchButton = document.getElementById("det-model-patch");
      if (patchButton) patchButton.onclick = () => patchPanel.editPatch(pObj.id);
      const splitButton = document.getElementById("det-split");
      if (splitButton) splitButton.onclick = () => guarded(() => openPieceSplit(uid));

      document.getElementById("det-go-whole").onclick = () => { captureCurrentScrolls(); state.rightView = "whole"; renderDetailPane(); };
      const muteBtn = document.getElementById("det-mute");
      if (muteBtn && ownItem) {
        muteBtn.onclick = () => {
          ownItem.enabled = !ownItem.enabled; tone(ownItem.enabled ? "snap" : "detach");
          if (ownItem.enabled) state.justSnappedUid = ownItem.uid; renderAll();
        };
      }
      const promBtn = document.getElementById("det-promote");
      if (promBtn && ownItem) {
        promBtn.onclick = () => {
          const id = "pc-" + Date.now();
          const layer = state.nav.kind === "agent" ? "agent" : "project";
          state.pieces[id] = { id, layer, title: pObj.title, body: pObj.body };
          delete ownItem.priv; ownItem.pieceId = id;
          tone("snap"); toast("已提升为共享提示词拼图，现在可通过上方标签多选分发"); renderAll();
        };
      }
      const delLibBtn = document.getElementById("det-del-lib");
      if (delLibBtn && !isPriv) {
        delLibBtn.onclick = () => {
          const used = pieceAssignedSummary(pObj.id);
          const tip = used.length ? `该拼图正用于：${used.join("、")}。确认从库中彻底删除并同步移出？` : `确认彻底删除「${pObj.title}」？`;
          if (!confirm(tip)) return;
          delete state.pieces[pObj.id];
          state.globalItems = state.globalItems.filter((x) => x.pieceId !== pObj.id);
          Object.values(state.agentStates).forEach((a) => { a.items = a.items.filter((x) => x.pieceId !== pObj.id); a.mutedGlobalPieceIds = a.mutedGlobalPieceIds.filter((x) => x !== pObj.id); });
          Object.values(state.projects).forEach((p) => { p.items = p.items.filter((x) => x.pieceId !== pObj.id); });
          state.selectedUid = null; tone("detach"); toast(`已删除提示词拼图「${pObj.title}」`); renderAll();
        };
      }
      finishScrollRestore();
      return;
    }

    /* 2. 整体显示（支持原地局部展开编辑、不跳离视角，且切换视图完整记忆阅读滚动位置！） */
    if (state.rightView === "whole") {
      let segs = [];
      let fullRaw = "";
      let summaryHead = "";
      const disk = live && !isGlobal ? live.contexts[key] : null;
      if (live && !isGlobal && (live.dirty || !live.contexts[key]?.preview)) {
        const explanation = live.dirty ? "保存草稿后更新编译稿。" :
          live.contexts[key]?.error?.message || "正在读取编译稿。";
        host.innerHTML = `<div class="inspector-doc"><p>${esc(explanation)}</p></div>`;
        finishScrollRestore();
        return;
      }

      if (live) {
        segs = compositionSegments(isGlobal ? null : compiled);
        fullRaw = compositionText(segs);
        summaryHead = `组合预览 · ${segs.length} 块 · ${isGlobal ? "全局" : state.nav.kind === "agent" ? "全局 → Agent" : "全局 → Agent → 项目"}`;
      } else if (isGlobal) {
        const act = globalBaseline();
        segs = act.map((it) => {
          const p = state.pieces[it.pieceId];
          return { uid: it.uid, markerUid: it.uid, layer: "global", title: p.title, text: p.body, scopeLabel: "全局" };
        });
        fullRaw = compositionText(segs);
        const scoped = live && state.globalItems.some(i => i.enabled && state.modelPatches.patches[i.pieceId]);
        summaryHead = `全局通用基线完整正文（共 ${segs.length} 段 · ${fmtBytes(byteLen(fullRaw))}）${scoped ? " · 模型补丁请在对应 Agent 预览" : ""}`;
      } else {
        const isProj = state.nav.kind === "project";
        segs = [...compiled.segs];
        fullRaw = compiled.fullText;
        if (isProj && state.showInheritedInProjectBoard) {
          const proj = state.projects[state.nav.id];
          const agCompiled = compileByKey(state, agentKey(proj.activeAgentId));
          const inherited = agCompiled.managed.map((m) => ({
            ...m, uid: `proj-inh:${proj.activeAgentId}:${m.pieceId || m.uid}`,
            scopeLabel: m.inherited ? "继承 · 全局" : `继承 · ${state.agentConfigs[proj.activeAgentId].name}`
          }));
          segs = [...inherited, ...segs];
          fullRaw = `<!-- [用户级继承] ${displayPath(agCompiled.path)} -->\n` + agCompiled.managed.map((m) => m.text).join("\n\n") + `\n\n<!-- [项目级文件] ${displayPath(compiled.path)} -->\n` + compiled.fullText;
        }
        const heading = live?.contexts[key]?.nativeSourcePath ? "本地规则与草稿预览" : "自上而下完整生效稿";
        summaryHead = `${heading}（共 ${segs.length} 段${isProj && state.showInheritedInProjectBoard ? " · 含全局与所选 Agent 继承" : ""}）`;
      }

      const allExpanded = segs.length > 0 && segs.every((s) => state.expandedWholeUids[s.uid]);

      const buildInlineDrawer = (seg) => {
        if (!state.expandedWholeUids[seg.uid]) return "";
        if (seg.uid === "__fm__" || seg.uid === "__base__" || seg.uid === "__base_ref__") {
          const proj = state.projects[state.nav.id];
          const cfg = state.agentConfigs[proj.activeAgentId];
          const isFm = seg.uid === "__fm__";
          return `
            <div class="folio-inline-drawer" data-inline-uid="${seg.uid}">
              <div class="explain-box" style="margin:0;">${cfg.plainDesc}</div>
              <div class="readonly-body" style="border-left-color:${isFm ? "var(--c-fm)" : "var(--c-base)"};">${esc(seg.text)}</div>
              <div class="folio-inline-foot">
                <span style="font-size:11px;color:var(--ink-3);">${isFm ? "YAML Frontmatter 头锁只读区" : "团队仓库原文件只读保护区"}</span>
                <div style="display:flex;gap:6px;">
                  <button type="button" class="btn btn-xs" data-inline-collapse="${seg.uid}">收起</button>
                  <button type="button" class="btn btn-xs btn-outline" data-open-detail-uid="${seg.uid}">独立视图 ↗</button>
                </div>
              </div>
            </div>
          `;
        }
        const { pObj, isPriv, ownItem, isInheritedView } = resolvePieceByUid(seg.uid);
        if (!pObj) return "";
        return `
          <div class="folio-inline-drawer" data-inline-uid="${seg.uid}">
            <div class="folio-inline-title-row">
              <input type="text" class="folio-inline-title" data-inline-title="${seg.uid}" value="${esc(pObj.title)}" placeholder="输入提示词拼图标题...">
              ${!isPriv ? `
                <select data-inline-layer="${seg.uid}" style="border:1px solid var(--hairline-strong);border-radius:3px;background:var(--bg);padding:4px 7px;font-size:11.5px;flex:none;">
                  <option value="global" ${pObj.layer === "global" ? "selected" : ""}>色系：全局</option>
                  <option value="agent" ${pObj.layer === "agent" ? "selected" : ""}>色系：Agent</option>
                  <option value="project" ${pObj.layer === "project" ? "selected" : ""}>色系：项目</option>
                </select>
              ` : ""}
            </div>
            ${renderMultiAssignHtml(pObj, isPriv, true)}
            <textarea class="folio-inline-editor" data-inline-body="${seg.uid}" spellcheck="false">${esc(pObj.body)}</textarea>
            <div class="folio-inline-foot">
              <div style="display:flex;gap:6px;align-items:center;">
                ${ownItem ? `<button type="button" class="btn btn-xs" data-inline-mute="${seg.uid}" title="停用后暂不写入 .md 文件，仍保留在当前列表随时恢复">${ownItem.enabled ? "暂不生效（停用）" : "恢复生效"}</button>` : ""}
                <span style="font-size:11px;color:var(--ink-3);">${isInheritedView ? "改写源拼图会同步所有引用端" : "实时保存，留在当前阅读位置"}</span>
              </div>
              <div style="display:flex;gap:6px;">
                <button type="button" class="btn btn-xs" data-inline-collapse="${seg.uid}">收起</button>
                <button type="button" class="btn btn-xs btn-outline" data-open-detail-uid="${seg.uid}">独立视图 ↗</button>
              </div>
            </div>
          </div>
        `;
      };

      const wholeView = isGlobal && state.wholeSubView === "disk" ? "folio" : state.wholeSubView;
      host.innerHTML = `
        <div class="whole-toolbar">
          <span>${summaryHead}</span>
          <div style="display:flex;align-items:center;gap:8px;">
            ${wholeView === "folio" ? `<button type="button" class="btn btn-xs" id="btn-whole-expand-all">${allExpanded ? "全部收起" : "全部展开编辑"}</button>` : ""}
            <div class="seg-switch">
              <button type="button" class="${wholeView === "folio" ? "active" : ""}" data-ws="folio">分段视图</button>
              <button type="button" class="${wholeView === "raw" ? "active" : ""}" data-ws="raw">组合 Markdown</button>
              ${live && !isGlobal ? `<button type="button" class="${wholeView === "disk" ? "active" : ""}" data-ws="disk">本地规则文件</button>` : ""}
            </div>
          </div>
        </div>
        ${live && !isGlobal && wholeView !== "disk" ? sourceNotices(disk?.preview) : ""}
        ${wholeView === "disk" ? `<div class="inspector-doc"><strong>当前磁盘正文</strong>
          <p class="patch-help">${hasExternalChange(disk) ? "文件已在本机改动。可在「磁盘差异」审阅变化。" : "这里显示规则文件当前的内容。"}</p>
          ${disk?.currentText == null ? "<p>当前没有可读取的本地规则文件。</p>" : `<pre class="source-pre">${esc(disk.currentText)}</pre>`}</div>` :
          wholeView === "raw" ? `<pre class="source-pre">${esc(fullRaw)}</pre>` : `<div class="folio-stream">${ 
          segs.map((seg, idx) => {
            const sty = LAYER_STYLE[seg.layer] || LAYER_STYLE.global;
            const expanded = Boolean(state.expandedWholeUids[seg.uid]);
            return `<article class="folio-piece ${state.selectedUid === seg.uid ? "is-selected" : ""} ${expanded ? "is-expanded" : ""}" style="--mat-color:${sty.swatch}" data-folio-uid="${seg.uid}">
              <div class="folio-head" data-toggle-expand="${seg.uid}" title="点击原地展开或收起局部编辑面板（不离开整体视角）">
                <div class="folio-head-left">
                  <span class="folio-num">${pad2(idx + 1)}</span>
                  <span class="folio-name" data-folio-name="${seg.uid}">${esc(seg.title)}</span>
                </div>
                <div class="folio-head-right">
                  <div class="folio-meta"><span>${esc(seg.scopeLabel || sty.zh)}</span><span data-folio-bytes="${seg.uid}">${fmtBytes(byteLen(seg.text))}</span></div>
                  <div class="folio-actions">
                    <button type="button" class="folio-act-btn ${expanded ? "expanded" : ""}" data-toggle-expand="${seg.uid}">${expanded ? "收起 ▴" : "展开 ▾"}</button>
                    <button type="button" class="folio-act-btn" data-open-detail-uid="${seg.uid}" title="切至「当前拼图」独立编辑（返回时自动记住当前滚动位置）">独立 ↗</button>
                  </div>
                </div>
              </div>
              ${markerLabel(seg.markerUid, pad2(idx + 1))}
              ${expanded ? buildInlineDrawer(seg) : `<div class="folio-content">${esc(seg.text)}</div>`}
              ${markerLabel(seg.markerUid, pad2(idx + 1), true)}
            </article>`;
          }).join("")
        }</div>`}
      `;

      host.querySelectorAll("[data-ws]").forEach((b) => {
        b.onclick = () => { captureCurrentScrolls(); state.wholeSubView = b.dataset.ws; renderDetailPane(); };
      });
      const expAllBtn = document.getElementById("btn-whole-expand-all");
      if (expAllBtn) {
        expAllBtn.onclick = () => {
          captureCurrentScrolls();
          if (allExpanded) segs.forEach((s) => { delete state.expandedWholeUids[s.uid]; });
          else segs.forEach((s) => { state.expandedWholeUids[s.uid] = true; });
          tone("tick");
          renderDetailPane();
        };
      }
      // 原地局部展开 / 收起（保持当前视角与阅读滚动位置不变！）
      host.querySelectorAll("[data-toggle-expand]").forEach((el) => {
        el.onclick = (e) => {
          if (e.target.closest("[data-open-detail-uid]")) return;
          e.stopPropagation();
          captureCurrentScrolls();
          const uid = el.dataset.toggleExpand;
          if (state.expandedWholeUids[uid]) delete state.expandedWholeUids[uid];
          else state.expandedWholeUids[uid] = true;
          state.selectedUid = uid;
          tone("tick");
          renderPuzzleBoard();
          renderDetailPane();
        };
      });
      host.querySelectorAll("[data-inline-collapse]").forEach((b) => {
        b.onclick = (e) => {
          e.stopPropagation();
          captureCurrentScrolls();
          delete state.expandedWholeUids[b.dataset.inlineCollapse];
          tone("tick");
          renderDetailPane();
        };
      });
      // 主动切至「当前拼图」独立视图（此时已记住整体显示滚动位置，返回时原封不动恢复！）
      host.querySelectorAll("[data-open-detail-uid]").forEach((b) => {
        b.onclick = (e) => {
          e.stopPropagation();
          selectPiece(b.dataset.openDetailUid, "detail");
        };
      });
      // 绑定所有已展开抽屉内的原地编辑与多选标签事件（编辑打字不重绘 detail-scroll，零失焦零跳动）
      host.querySelectorAll(".folio-inline-drawer").forEach((drawer) => {
        const uid = drawer.dataset.inlineUid;
        const { pObj, ownItem } = resolvePieceByUid(uid);
        if (!pObj) return;
        bindMultiAssignEvents(drawer, pObj);

        const nameEl = host.querySelector(`[data-folio-name="${CSS.escape(uid)}"]`);
        const byteEl = host.querySelector(`[data-folio-bytes="${CSS.escape(uid)}"]`);
        const syncInline = e => editorChanged(() => {
          if (nameEl) nameEl.textContent = pObj.title;
          if (byteEl) byteEl.textContent = fmtBytes(pieceStats(pObj).bytes);
        }, e.isComposing);
        const tIn = drawer.querySelector("[data-inline-title]");
        bindTextInput(tIn, e => { pObj.title = e.target.value || "未命名拼图"; syncInline(e); });
        const bIn = drawer.querySelector("[data-inline-body]");
        bindTextInput(bIn, e => { pObj.body = e.target.value; syncInline(e); });
        const lIn = drawer.querySelector("[data-inline-layer]");
        if (lIn) lIn.onchange = (e) => { pObj.layer = e.target.value; renderAll(); };
        const mBtn = drawer.querySelector("[data-inline-mute]");
        if (mBtn && ownItem) {
          mBtn.onclick = (e) => {
            e.stopPropagation();
            ownItem.enabled = !ownItem.enabled;
            tone(ownItem.enabled ? "snap" : "detach");
            renderAll();
          };
        }
      });

      finishScrollRestore();
      return;
    }

    /* 3. 磁盘差异 */
    if (live && !isGlobal) {
      const data = live.contexts[key];
      const target = live.targets[key];
      const message = !target ? "登记规则目录后即可比较磁盘文件和生成稿。" :
        live.dirty ? "等待草稿保存后生成差异。" : data?.error?.message || (data ? "当前磁盘与生成稿" : "正在读取目标文件…");
      host.innerHTML = `<div class="inspector-doc"><p>${esc(message)}</p>
        ${target && data?.diff ? liveDiff(data.diff) : ""}</div>`;
      finishScrollRestore();
      return;
    }
    if (isGlobal) {
      const dirtyAgents = activeAgentConfigs(state).filter((a) => isKeyDirty(agentKey(a.id)));
      if (!dirtyAgents.length) {
        const hasTargets = activeAgentConfigs(state).some(cfg => live?.targets[agentKey(cfg.id)]);
        const message = live ? hasTargets ? "当前没有可同步的用户级差异。" : "在对应的 Agent 页面登记规则目录后，可查看磁盘差异。" :
          "全局基线与全部已启用 Agent 的磁盘文件均已同步一致。";
        host.innerHTML = `<div style="padding:52px 20px;text-align:center;color:var(--ink-3);">${message}</div>`;
        finishScrollRestore();
        return;
      }
      host.innerHTML = `
        <div class="inspector-doc">
          <p style="margin:0;color:var(--ink-2);">以下 Agent 用户级文件因继承全局基线产生了待写入变更：</p>
          ${dirtyAgents.map((cfg) => {
            const k = agentKey(cfg.id);
            const c = compileByKey(state, k);
            const d = c.fileBytes - byteLen(state.disk[k] || "");
            return `<div class="ledger-row"><div><strong>${esc(cfg.name)}</strong><div style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${displayPathHtml(c.path)}</div></div><div style="display:flex;gap:8px;align-items:center;"><span style="font-family:var(--font-mono);color:var(--vermilion);">${d >= 0 ? "+" : ""}${d} B</span><button type="button" class="btn btn-xs btn-outline" data-nav="agent:${cfg.id}">看差异</button></div></div>`;
          }).join("")}
        </div>
      `;
      finishScrollRestore();
      return;
    }

    const baseText = state.extConflict[key] ?? state.disk[key] ?? "";
    const rows = diffLines(baseText, compiled.fullText);
    const adds = rows.filter((r) => r.t === "add").length;
    const dels = rows.filter((r) => r.t === "del").length;
    if (!adds && !dels) {
      host.innerHTML = `<div style="padding:52px 20px;text-align:center;color:var(--ink-3);">当前拼装稿与磁盘文件完全一致，无需写入。</div>`;
      finishScrollRestore();
      return;
    }
    host.innerHTML = `
      <div class="whole-toolbar" style="max-width:76ch;">
        <span>${state.extConflict[key] ? "对比基准：当前磁盘（含外部改动）" : "对比基准：上次写入版本"}</span>
        <span style="font-family:var(--font-mono);"><span style="color:var(--diff-add-ink);margin-right:10px;">+${adds} 行</span><span style="color:var(--diff-del-ink);">-${dels} 行</span></span>
      </div>
      <div class="diff-ledger">
        ${rows.map((r) => `<div class="diff-row ${r.t}"><span class="ln">${r.ln}</span><span>${r.t === "add" ? "+" : r.t === "del" ? "-" : " "}</span><span>${esc(r.s)}</span></div>`).join("")}
      </div>
    `;
    finishScrollRestore();
  }

  installJigsawDrag({
    getState: () => state, currentOwnItems, layerStyles: LAYER_STYLE,
    pad2, esc, fmtBytes, byteLen, summarize, tone, toast,
    renderAll: () => {
      paintedHtml.delete(document.getElementById("jigsaw-board"));
      renderAll();
    },
  });

  /* ==================== 10. 弹窗集合（含自定义 Agent 配置！） ==================== */
  const veil = document.getElementById("modal-veil");
  function openModal(title, mainHtml, footHtml) {
    document.getElementById("modal-title").textContent = title;
    document.getElementById("modal-main").innerHTML = mainHtml;
    document.getElementById("modal-bottom").innerHTML = footHtml || "";
    veil.hidden = false;
  }
  function closeModal() { veil.hidden = true; }
  document.getElementById("modal-x").onclick = closeModal;
  veil.addEventListener("click", (e) => { if (e.target === veil) closeModal(); });
  window.addEventListener("keydown", (e) => { if (e.key === "Escape" && !veil.hidden) closeModal(); });

  /* A. 新增核心能力：管理内置与自定义 Agent（启用扩展预设 + 自由添加新 Agent 与规则文件路径！） */
  function openManageAgentsModal() {
    if (live) {
      const rows = Object.values(state.agentConfigs).map(cfg => {
        return `<div class="ledger-row"><label><input type="checkbox" data-live-enable="${esc(cfg.id)}" ${cfg.enabled ? "checked" : ""}> ${esc(cfg.name)}</label>
        ${cfg.custom ? `<button type="button" class="btn btn-xs" data-manage-custom="${esc(cfg.id)}">编辑配置</button>` : ""}</div>`;
      }).join("");
      openModal("Agent 管理", rows, '<button type="button" class="btn" id="live-agent-done">完成</button><button type="button" class="btn btn-stamp" id="live-agent-add">添加自定义 Agent</button>');
      document.getElementById("live-agent-done").onclick = closeModal;
      document.getElementById("live-agent-add").onclick = () => openCustomAgent();
      for (const button of document.querySelectorAll("[data-manage-custom]")) {
        button.onclick = () => openCustomAgent({ id: button.dataset.manageCustom });
      }
      for (const input of document.querySelectorAll("[data-live-enable]")) input.onchange = () => {
        const id = input.dataset.liveEnable;
        if (!input.checked && Object.values(state.projects).some(p => p.enabledAgents.includes(id))) {
          input.checked = true;
          toast("请先处理引用该 Agent 的项目。");
          return;
        }
        state.agentConfigs[id].enabled = input.checked;
        if (state.nav.kind === "agent" && state.nav.id === id && !visibleAgentConfigs(state).some(cfg => cfg.id === id)) {
          state.nav = { kind: "global", id: null };
        }
        renderAll();
      };
      return;
    }
    const allCfgs = Object.values(state.agentConfigs);
    openModal("Agent 列表与自定义配置", `
      <div class="explain-box">
        启用或自定义的新 Agent 会自动出现在左侧导航栏、新建项目勾选表，以及每块提示词拼图的多选共用标签中。
      </div>

      <div class="field-group">
        <label>已收录与已自定义 Agent（勾选即在工作台启用）</label>
        <div class="agent-check-grid" id="ma-list" style="max-height:248px;overflow-y:auto;padding-right:4px;">
          ${allCfgs.map((c) => `
            <div class="agent-card-opt ${c.enabled ? "checked" : ""}" data-toggle-cfg="${c.id}">
              <div class="agent-card-opt-top">
                <span>${esc(c.name)}${c.custom ? " · 自定义" : ""}</span>
                <span>${c.enabled ? "已启用 ✓" : "未启用"}</span>
              </div>
              <div class="agent-card-opt-file" title="${esc(c.userFile)}">用户级：${esc(c.userFile.split("/").slice(-2).join("/"))}</div>
              <div class="agent-card-opt-file">项目内：${esc(c.projectFile)}</div>
            </div>
          `).join("")}
        </div>
      </div>

      <div style="border-top:1px solid var(--hairline);padding-top:14px;display:flex;flex-direction:column;gap:10px;">
        <strong style="font-size:13px;">+ 新增自定义 Agent</strong>
        <div class="two-col">
          <div class="field-group">
            <label>自定义 Agent 名称</label>
            <input type="text" id="ca-name" placeholder="例如：Trae、Kiro、Aider 或公司内部 Agent">
          </div>
          <div class="field-group">
            <label>项目内安全落盘方式</label>
            <select id="ca-mode">
              <option value="additive-local">独立私有文件叠加（不改原文件，推荐）</option>
              <option value="replace-override">同目录覆盖文件（自动并入原文件顶部保留）</option>
              <option value="dir-frontmatter">规则目录（自动锁定顶部 YAML Frontmatter）</option>
              <option value="managed-block">受控注释区块（保留文件原有手写内容）</option>
            </select>
          </div>
        </div>
        <div class="two-col">
          <div class="field-group">
            <label>本机用户级提示词文件路径</label>
            <input type="text" id="ca-userfile" placeholder="例如：~/.trae/rules.md">
          </div>
          <div class="field-group">
            <label>项目内规则文件相对路径</label>
            <input type="text" id="ca-projfile" placeholder="例如：.trae/rules/local.md 或 CONVENTIONS.md">
          </div>
        </div>
        <div>
          <button type="button" class="btn btn-stamp" id="btn-add-custom-agent">添加此自定义 Agent 并立即启用</button>
        </div>
      </div>
    `, `<button type="button" class="btn" id="ma-close">完成</button>`);

    document.getElementById("ma-close").onclick = closeModal;

    document.getElementById("ma-list").onclick = (e) => {
      const card = e.target.closest("[data-toggle-cfg]"); if (!card) return;
      const id = card.dataset.toggleCfg;
      const cfg = state.agentConfigs[id];
      if (cfg.enabled && activeAgentConfigs(state).length <= 1) { toast("至少保持启用一个 Agent"); return; }
      cfg.enabled = !cfg.enabled;
      if (cfg.enabled) {
        const k = agentKey(id);
        if (!(k in state.disk)) {
          const c = compileByKey(state, k);
          state.disk[k] = c.fullText; state.diskHash[k] = hashHex(c.fullText);
          state.fileSnaps[k] = [{ id: "origin-" + k, kind: "origin", time: stampNow(), note: "启用时冻结初版原件", content: c.fullText }];
        }
      } else if (state.nav.kind === "agent" && state.nav.id === id) {
        state.nav = { kind: "global", id: "root" };
      }
      tone("tick");
      renderAll();
      openManageAgentsModal();
    };

    document.getElementById("btn-add-custom-agent").onclick = () => {
      const name = document.getElementById("ca-name").value.trim();
      const userFile = document.getElementById("ca-userfile").value.trim();
      const projectFile = document.getElementById("ca-projfile").value.trim();
      const mode = document.getElementById("ca-mode").value;
      if (!name || !userFile || !projectFile) { toast("请填写自定义 Agent 名称、用户级路径和项目内路径"); return; }
      const id = "custom_" + Date.now();
      const baseFile = (mode === "replace-override" || mode === "additive-local") ? "AGENTS.md" : "";
      state.agentConfigs[id] = {
        id, name, enabled: true, custom: true, userFile, projectFile, baseFile,
        projectMode: mode, limitBytes: 32768, eol: "LF",
        defaultFm: mode === "dir-frontmatter" ? `---\ndescription: ${name} 本地提示词规则\ntrigger: always_on\n---` : "",
        plainDesc: MODE_PLAIN_DESC[mode](projectFile, baseFile)
      };
      state.agentStates[id] = { outerPrefix: "", outerSuffix: "", mutedGlobalPieceIds: [], markerCorrupted: false, paused: false, items: [] };
      const k = agentKey(id);
      const c = compileByKey(state, k);
      state.disk[k] = ""; state.diskHash[k] = "new-file";
      state.fileSnaps[k] = [{ id: "origin-" + k, kind: "origin", time: stampNow(), note: "自定义 Agent 初始原件", content: "" }];

      tone("snap");
      toast(`已添加自定义 Agent「${name}」，现已在左侧导航与多选标签中生效`);
      renderAll();
      openManageAgentsModal();
    };
  }

  /* B. 新建本地项目（目录选择 + 动态读取全部已启用 Agent + 大白话说明） */
  function openNewProjectModal() {
    if (live) return guarded(() => openLiveRegistration());
    const enabledCfgs = activeAgentConfigs(state);
    const picked = new Set(enabledCfgs.slice(0, 2).map((a) => a.id));
    openModal("新建本地项目", `
      <div class="field-group">
        <label>第一步 · 选择项目本地文件夹</label>
        <div class="dir-picker-row">
          <input type="text" id="np-dir" value="~/projects/order-service">
          <button type="button" class="btn btn-outline" id="np-browse">选择文件夹...</button>
        </div>
        <div class="dir-browser" id="np-dir-browser" hidden>
          <div style="font-size:11px;color:var(--ink-3);padding:2px 6px;">点选本地代码仓库目录（真实 Rust 版将直接呼出系统文件夹对话框）：</div>
          ${SAMPLE_DIRS.map((d) => `<button type="button" class="dir-entry" data-pd="${esc(d.path)}" data-pn="${esc(d.name)}"><span>📁 ${esc(d.path)}</span><span style="font-family:var(--font-sans);font-size:11px;color:var(--ink-3);">${esc(d.hint)}</span></button>`).join("")}
        </div>
      </div>

      <div class="field-group">
        <label>项目显示名称</label>
        <input type="text" id="np-name" value="order-service">
      </div>

      <div class="field-group">
        <div style="display:flex;justify-content:space-between;align-items:center;">
          <label>第二步 · 勾选本项目使用的 Agent（可多选，无需懂复杂模式）</label>
          <button type="button" class="btn btn-xs" id="np-custom-ag">+ 管理/自定义 Agent</button>
        </div>
        <div class="agent-check-grid" id="np-agents">
          ${enabledCfgs.map((a) => `
            <div class="agent-card-opt ${picked.has(a.id) ? "checked" : ""}" data-np-ag="${a.id}">
              <div class="agent-card-opt-top"><span>${esc(a.name)}</span><span>${picked.has(a.id) ? "✓" : ""}</span></div>
              <div class="agent-card-opt-file">${esc(a.projectFile)}</div>
            </div>
          `).join("")}
        </div>
      </div>

      <div class="explain-box" id="np-explain"></div>
    `, `<button type="button" class="btn" id="np-no">取消</button><button type="button" class="btn btn-stamp" id="np-ok">创建项目并进入拼装</button>`);

    const dirInp = document.getElementById("np-dir"), nameInp = document.getElementById("np-name");
    const browser = document.getElementById("np-dir-browser"), explain = document.getElementById("np-explain");
    const refresh = () => {
      const arr = [...picked].map((id) => state.agentConfigs[id]);
      explain.innerHTML = arr.length
        ? `<div style="font-weight:600;color:var(--ink);">对应落盘方案（自动保留原有规则，不污染团队仓库）：</div>` + arr.map((a) => `<div><strong>${esc(a.name)}</strong>：${a.plainDesc}</div>`).join("")
        : `<span style="color:var(--danger);">请至少勾选一个 Agent。</span>`;
    };
    refresh();

    document.getElementById("np-browse").onclick = async () => {
      if (typeof window.showDirectoryPicker === "function" && location.protocol !== "file:") {
        try { const h = await window.showDirectoryPicker(); dirInp.value = `~/projects/${h.name}`; nameInp.value = h.name; return; } catch (_) {}
      }
      browser.hidden = !browser.hidden;
    };
    browser.onclick = (e) => {
      const b = e.target.closest("[data-pd]"); if (!b) return;
      dirInp.value = b.dataset.pd; nameInp.value = b.dataset.pn; browser.hidden = true; tone("tick");
    };
    document.getElementById("np-custom-ag").onclick = openManageAgentsModal;
    document.getElementById("np-agents").onclick = (e) => {
      const c = e.target.closest("[data-np-ag]"); if (!c) return;
      const id = c.dataset.npAg;
      if (picked.has(id)) picked.delete(id); else picked.add(id);
      c.classList.toggle("checked", picked.has(id));
      c.querySelector(".agent-card-opt-top span:last-child").textContent = picked.has(id) ? "✓" : "";
      tone("tick"); refresh();
    };
    document.getElementById("np-no").onclick = closeModal;
    document.getElementById("np-ok").onclick = () => {
      const dir = dirInp.value.trim(), name = nameInp.value.trim() || "新项目", agList = [...picked];
      if (!dir || !agList.length) { toast("请填写路径并至少选择一个 Agent"); return; }
      const pid = "proj-" + Date.now();
      const baseMap = {}, fmMap = {};
      agList.forEach((aid) => {
        const cfg = state.agentConfigs[aid];
        if (cfg.baseFile && !baseMap[cfg.baseFile]) baseMap[cfg.baseFile] = `# ${name} 仓库原规范（${cfg.baseFile} · 只读保留）\n- 自动继承既有项目约定。`;
        if (cfg.projectMode === "dir-frontmatter") fmMap[aid] = cfg.defaultFm || "---\ndescription: 本地项目规则\ntrigger: always_on\n---";
      });
      state.projects[pid] = { id: pid, name, dir, enabledAgents: agList, activeAgentId: agList[0], eol: "LF", baseContentByFile: baseMap, pendingBaseUpdate: null, frontmatterByAgent: fmMap, paused: false, items: [] };
      agList.forEach((aid) => {
        const k = projKey(pid, aid);
        const c = compileByKey(state, k);
        state.disk[k] = ""; state.diskHash[k] = "new-file";
        state.fileSnaps[k] = [{ id: "origin-" + k, kind: "origin", time: stampNow(), note: "新建项目初始原件", content: c.originBase || "" }];
      });
      state.nav = { kind: "project", id: pid }; state.selectedUid = null; state.rightView = "detail";
      closeModal(); tone("snap"); toast(`已创建项目「${name}」`); renderAll();
    };
  }

  /* C. 项目设置 */
  function openProjectSettingsModal() {
    if (live) {
      const p = state.projects[state.nav.id];
      openModal("项目设置", `<div class="field-group"><label for="live-project-name">项目名称</label>
        <input id="live-project-name" value="${esc(p.name)}"></div>
        <div class="field-group"><label for="live-project-eol">换行符</label><select id="live-project-eol">
        <option ${p.eol === "LF" ? "selected" : ""}>LF</option><option ${p.eol === "CRLF" ? "selected" : ""}>CRLF</option></select></div>
        <p class="transaction-path"><code>${displayPathHtml(p.dir)}</code></p>`,
      '<button type="button" class="btn" id="live-project-register">登记 Agent 目标…</button><button type="button" class="btn btn-stamp" id="live-project-save">保存设置</button>');
      document.getElementById("live-project-register").onclick = () => guarded(() => openLiveRegistration(null, p));
      document.getElementById("live-project-save").onclick = () => {
        p.name = document.getElementById("live-project-name").value.trim() || p.name;
        p.eol = document.getElementById("live-project-eol").value;
        closeModal(); renderAll();
      };
      return;
    }
    const p = state.projects[state.nav.id];
    const picked = new Set(p.enabledAgents);
    const enabledCfgs = activeAgentConfigs(state);
    openModal(`项目设置 · ${p.name}`, `
      <div class="two-col">
        <div class="field-group"><label>项目名称</label><input type="text" id="ps-name" value="${esc(p.name)}"></div>
        <div class="field-group"><label>换行符</label><select id="ps-eol"><option value="LF" ${p.eol === "LF" ? "selected" : ""}>LF</option><option value="CRLF" ${p.eol === "CRLF" ? "selected" : ""}>CRLF</option></select></div>
      </div>
      <div class="field-group"><label>项目路径</label><input type="text" id="ps-dir" value="${esc(p.dir)}"></div>
      <div class="field-group">
        <label>本项目启用的 Agent（可多选，含自定义 Agent）</label>
        <div class="agent-check-grid" id="ps-agents">
          ${enabledCfgs.map((a) => `<div class="agent-card-opt ${picked.has(a.id) ? "checked" : ""}" data-ps-ag="${a.id}"><div class="agent-card-opt-top"><span>${esc(a.name)}</span><span>${picked.has(a.id) ? "✓" : ""}</span></div><div class="agent-card-opt-file">${esc(a.projectFile)}</div></div>`).join("")}
        </div>
      </div>
    `, `<button type="button" class="btn btn-danger" id="ps-del" style="margin-right:auto;">移出项目</button><button type="button" class="btn" id="ps-no">取消</button><button type="button" class="btn btn-stamp" id="ps-ok">保存</button>`);
    document.getElementById("ps-agents").onclick = (e) => {
      const c = e.target.closest("[data-ps-ag]"); if (!c) return;
      const id = c.dataset.psAg;
      if (picked.has(id) && picked.size === 1) { toast("至少保留一个 Agent"); return; }
      if (picked.has(id)) picked.delete(id); else picked.add(id);
      c.classList.toggle("checked", picked.has(id));
      c.querySelector(".agent-card-opt-top span:last-child").textContent = picked.has(id) ? "✓" : "";
    };
    document.getElementById("ps-no").onclick = closeModal;
    document.getElementById("ps-ok").onclick = () => {
      p.name = document.getElementById("ps-name").value.trim() || p.name;
      p.dir = document.getElementById("ps-dir").value.trim() || p.dir;
      p.eol = document.getElementById("ps-eol").value;
      p.enabledAgents = [...picked];
      if (!p.enabledAgents.includes(p.activeAgentId)) p.activeAgentId = p.enabledAgents[0];
      p.enabledAgents.forEach((aid) => {
        const k = projKey(p.id, aid);
        if (!(k in state.disk)) {
          state.disk[k] = ""; state.diskHash[k] = "new-file";
          state.fileSnaps[k] = [{ id: "origin-" + k, kind: "origin", time: stampNow(), note: "新增 Agent 初始原件", content: "" }];
        }
      });
      closeModal(); toast("已更新项目设置"); renderAll();
    };
    document.getElementById("ps-del").onclick = () => {
      if (!confirm(`仅从管理器移出「${p.name}」，不删除磁盘真实文件。确认？`)) return;
      delete state.projects[p.id];
      const next = Object.keys(state.projects)[0];
      state.nav = next ? { kind: "project", id: next } : { kind: "global", id: "root" };
      state.selectedUid = null; closeModal(); toast("已移出该项目"); renderAll();
    };
  }

  /* D. 新建提示词拼图（直接支持多选要加入的 Agent 或项目，非强制！） */
  function openNewPieceModal() {
    const defLayer = state.nav.kind === "global" ? "global" : state.nav.kind === "agent" ? "agent" : "project";
    const agents = activeAgentConfigs(state);
    const projs = Object.values(state.projects);
    const pickGlobal = defLayer === "global";
    const pickAgents = new Set(state.nav.kind === "agent" ? [state.nav.id] : []);
    const pickProjs = new Set(state.nav.kind === "project" ? [state.nav.id] : []);

    openModal("新建提示词拼图", `
      <div class="two-col">
        <div class="field-group"><label>拼图名称</label><input type="text" id="np-title" placeholder="例如：禁止顺手修改无关代码"></div>
        <div class="field-group">
          <label>主色系分类（便于拼图板视觉识别）</label>
          <select id="np-layer">
            <option value="global" ${defLayer === "global" ? "selected" : ""}>全局（青石墨）</option>
            <option value="agent" ${defLayer === "agent" ? "selected" : ""}>Agent（橄榄青铜）</option>
            <option value="project" ${defLayer === "project" ? "selected" : ""}>项目（暖赤陶）</option>
          </select>
        </div>
      </div>

      <div class="assign-panel">
        <div class="assign-row">
          <div class="assign-row-head"><span>创建后直接加入到哪些位置（均可多选或全部留空仅入库）</span></div>
          <div class="multi-chips" id="np-chips">
            <button type="button" class="toggle-chip ${pickGlobal ? "on-accent" : ""}" data-np-g="1">${pickGlobal ? "✓" : "+"} 全局通用基线</button>
            ${agents.map((a) => `<button type="button" class="toggle-chip ${pickAgents.has(a.id) ? "on" : ""}" data-np-a="${a.id}">${pickAgents.has(a.id) ? "✓" : "+"} ${esc(a.name)}</button>`).join("")}
            ${projs.map((p) => `<button type="button" class="toggle-chip ${pickProjs.has(p.id) ? "on" : ""}" data-np-p="${p.id}">${pickProjs.has(p.id) ? "✓" : "+"} 项目:${esc(p.name)}</button>`).join("")}
          </div>
        </div>
      </div>

      <div class="field-group"><label>Markdown 提示词正文</label><textarea id="np-body" placeholder="## 规则标题&#10;- 具体内容..."></textarea></div>
    `, `<button type="button" class="btn" id="np-no">取消</button><button type="button" class="btn btn-stamp" id="np-ok">创建提示词拼图</button>`);

    let useGlobal = pickGlobal;
    document.getElementById("np-chips").onclick = (e) => {
      const btn = e.target.closest("button"); if (!btn) return;
      if (btn.dataset.npG) {
        useGlobal = !useGlobal;
        btn.classList.toggle("on-accent", useGlobal);
        btn.textContent = (useGlobal ? "✓ " : "+ ") + "全局通用基线";
      } else if (btn.dataset.npA) {
        const id = btn.dataset.npA;
        if (pickAgents.has(id)) pickAgents.delete(id); else pickAgents.add(id);
        btn.classList.toggle("on", pickAgents.has(id));
        btn.textContent = (pickAgents.has(id) ? "✓ " : "+ ") + state.agentConfigs[id].name;
      } else if (btn.dataset.npP) {
        const id = btn.dataset.npP;
        if (pickProjs.has(id)) pickProjs.delete(id); else pickProjs.add(id);
        btn.classList.toggle("on", pickProjs.has(id));
        btn.textContent = (pickProjs.has(id) ? "✓ " : "+ ") + "项目:" + state.projects[id].name;
      }
      tone("tick");
    };

    document.getElementById("np-no").onclick = closeModal;
    document.getElementById("np-ok").onclick = () => {
      const title = document.getElementById("np-title").value.trim();
      const body = document.getElementById("np-body").value.trim();
      const layer = document.getElementById("np-layer").value;
      if (!title || !body) { toast("请填写名称与正文"); return; }
      const id = "pc-" + Date.now();
      state.pieces[id] = { id, layer, title, body };
      let focusUid = "lib:" + id;
      if (useGlobal) {
        const u = "u" + (++state.seq); state.globalItems.push({ uid: u, pieceId: id, enabled: true });
        if (state.nav.kind === "global") focusUid = u;
      }
      pickAgents.forEach((aid) => {
        const u = "u" + (++state.seq); state.agentStates[aid].items.push({ uid: u, pieceId: id, enabled: true });
        if (state.nav.kind === "agent" && state.nav.id === aid) focusUid = u;
      });
      pickProjs.forEach((pid) => {
        const u = "u" + (++state.seq); state.projects[pid].items.push({ uid: u, pieceId: id, enabled: true });
        if (state.nav.kind === "project" && state.nav.id === pid) focusUid = u;
      });
      state.selectedUid = focusUid;
      state.justSnappedUid = focusUid;
      state.rightView = "detail";
      closeModal(); tone("snap"); toast(`已创建提示词拼图「${title}」`); renderAll();
    };
  }

  /* E. 双层快照中心、拆解导入、安全写盘与批量同步 */
  let snapTab = "current";
  function openSnapshotsModal(tab = "current") { snapTab = tab; renderSnapshotsModal(); }
  function renderSnapshotsModal() {
    const isGlobal = state.nav.kind === "global";
    const key = currentPhysicalKey(state);
    const compiled = key ? compileByKey(state, key) : null;
    const curList = isGlobal ? state.globalSnaps : (state.fileSnaps[key] || []);
    const wsList = state.workspaceSnaps;

    let body = `
      <div class="modal-tabs">
        <button type="button" class="modal-tab ${snapTab === "current" ? "active" : ""}" data-st="current">${isGlobal ? "全局基线快照" : "当前文件快照"} (${curList.length})</button>
        <button type="button" class="modal-tab ${snapTab === "workspace" ? "active" : ""}" data-st="workspace">全库工作区快照 (${wsList.length})</button>
      </div>
    `;
    if (snapTab === "current") {
      body += isGlobal ? `
        <div class="explain-box"><strong>作用域：仅针对「全局通用基线」拼图序列</strong></div>
        <div class="snap-create-bar"><input type="text" id="sn-note" placeholder="输入手动快照备注..."><button type="button" class="btn btn-stamp" id="sn-create">+ 新建全局快照</button></div>
        <div style="display:flex;flex-direction:column;gap:8px;">${curList.map((s, i) => `<div class="ledger-row manual"><div><strong>全局快照 #${curList.length - i}</strong><div style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${esc(s.time)} · ${esc(s.note)}</div></div><button type="button" class="btn btn-xs btn-stamp" data-rs-g="${i}">恢复</button></div>`).join("")}</div>
      ` : `
        <div class="explain-box"><div><strong>作用域：仅针对当前物理文件</strong></div><div>路径：<code>${esc(compiled.path)}</code></div></div>
        <div class="snap-create-bar"><input type="text" id="sn-note" placeholder="输入手动快照备注..."><button type="button" class="btn btn-stamp" id="sn-create">+ 新建文件快照</button></div>
        <div style="display:flex;flex-direction:column;gap:8px;">${curList.map((s, i) => `<div class="ledger-row ${s.kind === "origin" ? "origin" : s.kind === "manual" ? "manual" : ""}"><div><strong>${s.kind === "origin" ? "初版冻结原件" : s.kind === "manual" ? "手动文件快照" : `写盘前自动快照 #${curList.length - i}`}</strong> <span style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${fmtBytes(byteLen(s.content))}</span><div style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${esc(s.time)} · ${esc(s.note)}</div></div><div style="display:flex;gap:5px;"><button type="button" class="btn btn-xs btn-outline" data-vs-f="${i}">查阅</button><button type="button" class="btn btn-xs btn-stamp" data-rs-f="${i}">恢复</button></div></div>`).join("")}</div>
        <pre class="source-pre" id="snap-pre" hidden style="max-height:190px;overflow:auto;"></pre>
      `;
    } else {
      body += `
        <div class="explain-box"><strong>作用域：整个工作区</strong>（打包保存全部提示词拼图 + 全局 + 全部 Agent（含自定义）+ 全部项目）。</div>
        <div class="snap-create-bar"><input type="text" id="sn-ws-note" placeholder="输入全库快照备注..."><button type="button" class="btn btn-stamp" id="sn-ws-create">+ 新建全库快照</button></div>
        <div style="display:flex;flex-direction:column;gap:8px;">${wsList.map((s, i) => `<div class="ledger-row manual"><div><strong>全库快照 #${wsList.length - i}</strong> <span style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${s.pieceCount} 拼图 · ${s.projCount} 项目</span><div style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${esc(s.time)} · ${esc(s.note)}</div></div><button type="button" class="btn btn-xs btn-stamp" data-rs-ws="${i}">回滚全库</button></div>`).join("")}</div>
      `;
    }
    openModal("快照与版本回滚", body, `<button type="button" class="btn" id="sn-x">关闭</button>`);
    document.getElementById("sn-x").onclick = closeModal;
    document.querySelectorAll("[data-st]").forEach((b) => { b.onclick = () => { snapTab = b.dataset.st; renderSnapshotsModal(); }; });
    if (snapTab === "current") {
      document.getElementById("sn-create").onclick = () => {
        const note = document.getElementById("sn-note").value.trim() || "手动留档快照";
        if (isGlobal) state.globalSnaps.unshift({ id: "gs-" + Date.now(), time: stampNow(), note, payload: JSON.stringify(state.globalItems) });
        else state.fileSnaps[key].unshift({ id: "mf-" + Date.now(), kind: "manual", time: stampNow(), note, content: compiled.fullText });
        tone("snap"); toast("已创建手动快照"); renderAll(); renderSnapshotsModal();
      };
      document.querySelectorAll("[data-vs-f]").forEach((b) => { b.onclick = () => { const pre = document.getElementById("snap-pre"); pre.hidden = false; pre.textContent = curList[Number(b.dataset.vsF)].content; }; });
      document.querySelectorAll("[data-rs-f]").forEach((b) => {
        b.onclick = () => {
          const s = curList[Number(b.dataset.rsF)];
          state.disk[key] = s.content; state.diskHash[key] = hashHex(s.content); delete state.extConflict[key];
          state.rightView = "diff"; closeModal(); tone("stamp"); toast("已恢复文件快照，可在「磁盘差异」核对"); renderAll();
        };
      });
      document.querySelectorAll("[data-rs-g]").forEach((b) => {
        b.onclick = () => { state.globalItems = JSON.parse(curList[Number(b.dataset.rsG)].payload); closeModal(); tone("stamp"); toast("已恢复全局基线快照"); renderAll(); };
      });
    } else {
      document.getElementById("sn-ws-create").onclick = () => {
        const note = document.getElementById("sn-ws-note").value.trim() || "手动全库备份";
        state.workspaceSnaps.unshift({
          id: "ws-" + Date.now(), time: stampNow(), note,
          pieceCount: Object.keys(state.pieces).length, projCount: Object.keys(state.projects).length,
          payload: JSON.stringify({ pieces: state.pieces, globalItems: state.globalItems, agentConfigs: state.agentConfigs, agentStates: state.agentStates, projects: state.projects })
        });
        tone("snap"); toast("已创建全库快照"); renderAll(); renderSnapshotsModal();
      };
      document.querySelectorAll("[data-rs-ws]").forEach((b) => {
        b.onclick = () => {
          const s = wsList[Number(b.dataset.rsWs)];
          if (!confirm(`确认将整个工作区回滚至「${s.note}」？`)) return;
          const d = JSON.parse(s.payload);
          state.pieces = d.pieces; state.globalItems = d.globalItems; state.agentConfigs = d.agentConfigs; state.agentStates = d.agentStates; state.projects = d.projects;
          state.selectedUid = null; closeModal(); tone("stamp"); toast("已回滚工作区配置"); renderAll();
        };
      });
    }
  }

  function openSplitModal() {
    const sample = `## 代码简洁约定\n- 优先删除冗余封装，保持函数单一职责。\n\n## 测试与交付纪律\n- 每次逻辑改动后执行最小相关单测并给出真实输出。`;
    openModal("按二级标题拆解导入提示词拼图", `
      <div class="field-group">
        <div style="display:flex;justify-content:space-between;"><label>粘贴既有长篇 Markdown（按 ## 自动切块）</label><button type="button" class="btn btn-xs btn-outline" id="sp-fill">填入示例</button></div>
        <textarea id="sp-in" placeholder="粘贴包含多个 ## 标题的正文..."></textarea>
      </div>
      <div id="sp-out" style="display:flex;flex-direction:column;gap:6px;"></div>
    `, `<button type="button" class="btn" id="sp-no">取消</button><button type="button" class="btn btn-stamp" id="sp-go" disabled>拆解并拼入</button>`);
    const inp = document.getElementById("sp-in"), out = document.getElementById("sp-out"), go = document.getElementById("sp-go");
    let parts = [];
    const parse = () => {
      const raw = inp.value.trim();
      parts = raw ? raw.split(/(?=^##\s+)/m).map((s) => s.trim()).filter(Boolean).map((p, i) => ({ title: p.split("\n")[0].replace(/^#+\s*/, "").trim() || `导入拼图 ${i + 1}`, body: p })) : [];
      go.disabled = !parts.length;
      out.innerHTML = parts.map((p, i) => `<div class="ledger-row"><span><strong>${pad2(i + 1)}</strong> ${esc(p.title)}</span><span style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${fmtBytes(byteLen(p.body))}</span></div>`).join("");
    };
    inp.oninput = parse;
    document.getElementById("sp-fill").onclick = () => { inp.value = sample; parse(); };
    document.getElementById("sp-no").onclick = closeModal;
    go.onclick = () => {
      const layer = state.nav.kind === "global" ? "global" : state.nav.kind === "agent" ? "agent" : "project";
      parts.forEach((p, i) => {
        const id = "imp-" + Date.now() + "-" + i;
        state.pieces[id] = { id, layer, title: p.title, body: p.body };
        const uid = "u" + (++state.seq);
        currentOwnItems().push({ uid, pieceId: id, enabled: true });
        state.selectedUid = uid; state.justSnappedUid = uid;
      });
      closeModal(); tone("snap"); toast(`已拆解导入 ${parts.length} 块提示词拼图`); renderAll();
    };
  }

  function writePhysicalKey(key, force = false) {
    if (key.startsWith("agent:")) {
      const aid = key.slice(6);
      if (state.agentStates[aid].markerCorrupted) {
        openModal("安全拦截 · 受控注释标记残缺", `<p style="margin:0;color:var(--ink-2);">文件 <code>${esc(state.agentConfigs[aid].userFile)}</code> 缺少结束标记，已阻止自动写盘保护外部手写内容。</p>`,
          `<button type="button" class="btn" id="m-no">取消</button><button type="button" class="btn btn-stamp" id="m-fix">补全标记并解锁</button>`);
        document.getElementById("m-no").onclick = closeModal;
        document.getElementById("m-fix").onclick = () => { state.agentStates[aid].markerCorrupted = false; closeModal(); toast("已修复标记"); renderAll(); };
        return false;
      }
    }
    if (!force && state.extConflict[key]) {
      const ext = state.extConflict[key];
      const next = compileByKey(state, key).fullText;
      const rows = diffLines(ext, next);
      openModal("写盘冲突拦截 · 检测到外部改动", `
        <p style="margin:0;color:var(--ink-2);">磁盘实时哈希与上次记录不一致，已阻止静默覆盖：</p>
        <div class="diff-ledger" style="max-height:240px;overflow-y:auto;">${rows.map((r) => `<div class="diff-row ${r.t}"><span class="ln">${r.ln}</span><span>${r.t === "add" ? "+" : r.t === "del" ? "-" : " "}</span><span>${esc(r.s)}</span></div>`).join("")}</div>
      `, `<button type="button" class="btn" id="m-no">取消</button><button type="button" class="btn btn-outline" id="m-abs">吸收为私有拼图</button><button type="button" class="btn btn-danger" id="m-f">备份外部版并覆写</button>`);
      document.getElementById("m-no").onclick = closeModal;
      document.getElementById("m-abs").onclick = () => {
        const uid = "u" + (++state.seq);
        currentOwnItems().push({ uid, enabled: true, priv: { title: "外部改动吸收片段", body: "## 外部编辑器新增规则\n- 保留在外部编辑器手写的本地约束。" } });
        delete state.extConflict[key]; state.selectedUid = uid; closeModal(); tone("snap"); toast("已吸收为私有拼图"); renderAll();
      };
      document.getElementById("m-f").onclick = () => {
        state.fileSnaps[key].unshift({ id: "ext-" + Date.now(), kind: "auto", time: stampNow(), note: "冲突覆写前抢救的外部版", content: ext });
        delete state.extConflict[key]; closeModal(); writePhysicalKey(key, true);
      };
      return false;
    }

    const c = compileByKey(state, key);
    const prev = state.disk[key] || "";
    if (prev !== c.fullText) {
      if (!state.fileSnaps[key]) state.fileSnaps[key] = [];
      state.fileSnaps[key].unshift({ id: "s-" + Date.now(), kind: "auto", time: stampNow(), note: `写盘前自动快照 (${fmtBytes(byteLen(prev))})`, content: prev });
      state.disk[key] = c.fullText;
      state.diskHash[key] = hashHex(c.fullText);
    }
    tone("stamp");
    toast(`已安全写入 ${c.path.split("/").pop()}，重启对应 Agent 生效`);
    renderAll();
    return true;
  }

  function openBatchSyncModal(filterKeys = null) {
    const keys = filterKeys || allPhysicalKeys(state).filter((k) => isKeyDirty(k));
    openModal(`批量同步 ${keys.length} 个待更新文件`, `
      <div style="display:flex;flex-direction:column;gap:8px;">
        ${keys.map((k) => {
          const c = compileByKey(state, k);
          const d = c.fileBytes - byteLen(state.disk[k] || "");
          const blocked = Boolean(state.extConflict[k] || (k.startsWith("agent:") && state.agentStates[k.slice(6)].markerCorrupted));
          return `<div class="ledger-row"><div><strong>${esc(c.label)}</strong><div style="font-family:var(--font-mono);font-size:11px;color:var(--ink-3);">${esc(c.path)}</div></div><span style="font-family:var(--font-mono);color:${blocked ? "var(--danger)" : "var(--vermilion)"};">${blocked ? "含冲突跳过" : (d >= 0 ? "+" : "") + d + " B"}</span></div>`;
        }).join("")}
      </div>
    `, `<button type="button" class="btn" id="ba-no">取消</button><button type="button" class="btn btn-stamp" id="ba-go">一键同步全部安全文件</button>`);
    document.getElementById("ba-no").onclick = closeModal;
    document.getElementById("ba-go").onclick = () => {
      let ok = 0;
      keys.forEach((k) => {
        if (state.extConflict[k] || (k.startsWith("agent:") && state.agentStates[k.slice(6)].markerCorrupted)) return;
        writePhysicalKey(k, false); ok++;
      });
      closeModal(); toast(`已批量安全写入 ${ok} 个规则文件`);
    };
  }

  /* ==================== 11. 全局事件绑定 ==================== */
  // The embedded live workbench keeps the original board and uses Rust for file decisions.
  function captureWorkspace() {
    const board = items => items.map(i => ({
      uid: i.uid, enabled: i.enabled, pieceId: i.pieceId || null,
      privPiece: i.priv ? { ...i.priv, body: i.priv.body.replace(/\r\n?/g, "\n") } : null,
    }));
    const pieces = Object.fromEntries(Object.entries(state.pieces).map(([id, piece]) =>
      [id, { ...piece, body: piece.body.replace(/\r\n?/g, "\n") }]));
    const agentConfigs = Object.fromEntries(Object.entries(state.agentConfigs).map(([id, cfg]) => {
      const { plainDesc, defaultFm, ...value } = cfg;
      return [id, { ...value, defaultFrontmatter: defaultFm || null }];
    }));
    const agentStates = Object.fromEntries(Object.entries(state.agentStates).map(([id, a]) => [
      id, { items: board(a.items), paused: a.paused, mutedGlobalPieceIds: a.mutedGlobalPieceIds },
    ]));
    const projects = Object.fromEntries(Object.entries(state.projects).map(([id, p]) => {
      const { baseContentByFile, pendingBaseUpdate, items, ...value } = p;
      return [id, { ...value, items: board(items) }];
    }));
    return { schemaVersion: 2, revision: live.revision, pieces, globalItems: board(state.globalItems), agentConfigs, agentStates, projects, modelPatches: state.modelPatches,
      uiPrefs: { dark: document.documentElement.dataset.theme === "dark", muted: !soundOn, showInherited: state.showInheritedInProjectBoard },
    };
  }

  function applyWorkspace(workspace) {
    const board = items => items.map(i => ({ uid: i.uid, enabled: i.enabled, ...(i.privPiece ? { priv: i.privPiece } : { pieceId: i.pieceId }) }));
    state.pieces = workspace.pieces;
    state.importedSources = workspace.importedSources || {};
    state.modelPatches = workspace.modelPatches;
    state.globalItems = board(workspace.globalItems);
    state.agentConfigs = Object.fromEntries(Object.entries(workspace.agentConfigs).map(([id, cfg]) => {
      const { defaultFrontmatter, ...config } = cfg;
      const name = id === "codex" && !cfg.custom && cfg.name === "Codex" ? "Codex CLI" : cfg.name;
      return [id, { ...config, name, defaultFm: defaultFrontmatter,
        plainDesc: BUILTIN_AGENT_TEMPLATES[id]?.plainDesc || "按登记范围生成规则预览。" }];
    }));
    state.agentStates = Object.fromEntries(Object.entries(workspace.agentStates).map(([id, a]) => [id, { ...a, items: board(a.items) }]));
    state.projects = Object.fromEntries(Object.entries(workspace.projects).map(([id, p]) => [
      id, { ...p, items: board(p.items), baseContentByFile: {}, pendingBaseUpdate: null },
    ]));
    if ((state.nav.kind === "project" && !state.projects[state.nav.id]) ||
        (state.nav.kind === "agent" && !visibleAgentConfigs(state).some(cfg => cfg.id === state.nav.id))) {
      state.nav = { kind: "global", id: null };
      state.selectedUid = null;
    }
    const prefs = workspace.uiPrefs;
    document.documentElement.dataset.theme = prefs.dark ? "dark" : "light";
    document.getElementById("btn-theme").textContent = prefs.dark ? "暖石" : "墨色";
    soundOn = !prefs.muted;
    document.getElementById("btn-sound").textContent = soundOn ? "声效 · 开" : "声效 · 关";
    state.showInheritedInProjectBoard = prefs.showInherited;
    live.repaint = true;
  }

  let loadingContext;
  function refreshCurrentContext() {
    const key = currentPhysicalKey(state);
    if (!key || live.contexts[key] || live.dirty || live.recovery || !live.ready) return;
    const tag = key + "/" + live.revision + "/" + live.generation;
    if (loadingContext === tag) return;
    loadingContext = tag;
    live.context(key).then(data => {
      if (!data || currentPhysicalKey(state) !== key) return;
      state.disk[key] = data.currentText || "";
      if (key.startsWith("proj:")) {
        const [, pid, aid] = key.split(":");
        const cfg = state.agentConfigs[aid];
        state.projects[pid].baseContentByFile[cfg.baseFile] = data.teamText || "";
        state.projects[pid].pendingBaseUpdate = data.baseChanged ? (data.teamText || " ") : null;
      }
      scheduleContextPaint();
    }).catch(error => toast(error.message)).finally(() => {
      if (loadingContext === tag) loadingContext = null;
    });
  }

  function liveUpdate(reason) {
    const badge = document.getElementById("draft-status");
    const bar = document.getElementById("draft-bar");
    const time = document.getElementById("draft-time");
    const save = document.getElementById("btn-save-now");
    bar.hidden = false;
    bar.dataset.state = live.saveFailed ? "error" : "normal";
    if (badge.textContent !== live.status) badge.textContent = live.status;
    time.hidden = !live.savedAt || live.dirty;
    if (!time.hidden) {
      time.dateTime = live.savedAt.toISOString();
      time.textContent = live.savedAt.toLocaleTimeString("zh-CN", { hour12: false });
    }
    save.disabled = !live.ready || live.recovery || !live.dirty || (live.status === "正在保存草稿");
    save.textContent = live.saveFailed ? "重试保存" : "保存草稿";
    if (reason === "status") return;
    const patchButton = document.getElementById("btn-model-patches");
    const pending = Object.values(state.modelPatches.reviews).filter(review => review.pending).length;
    patchButton.disabled = !live.ready || live.recovery;
    patchButton.textContent = pending ? `模型与补丁（${pending} 待复核）` : "模型与补丁";
    document.getElementById("btn-draft-recover").hidden = !live.hasBackup || live.recovery;
    document.documentElement.dataset.workspaceReady = live.ready && !live.recovery ? "true" : "false";
    if (live.repaint) {
      live.repaint = false;
      renderAll();
    } else {
      scheduleContextPaint(reason === "saved" ? NAV_PAINT | TOP_PAINT | DETAIL_PAINT : CONTEXT_PAINT);
    }
    refreshCurrentContext();
    if (live.ready && !live.recovery && !live.dirty) refreshOtherContexts();
  }

  let backgroundContextTimer;
  let loadingOther = false;
  function refreshOtherContexts() {
    if (backgroundContextTimer || loadingOther) return;
    backgroundContextTimer = setTimeout(async () => {
      backgroundContextTimer = 0;
      if (live.dirty || live.recovery) return;
      const current = currentPhysicalKey(state);
      const next = Object.entries(live.targets).find(([key, target]) =>
        target.writeAvailable && target.owner === key && current !== key && !live.contexts[key]);
      if (!next) return;
      loadingOther = true;
      let data;
      try { data = await live.context(next[0]); }
      catch { /* Keep foreground work available when a background target cannot be read. */ }
      finally { loadingOther = false; }
      if (data) {
        scheduleContextPaint(NAV_PAINT | TOP_PAINT);
        refreshOtherContexts();
      }
    }, 120);
  }

  function liveDiff(rows = [], original = "当前本地", result = "工具生成") {
    if (!rows.some(r => r.kind !== "equal")) return '<p class="explain-box">正文没有行差异。请核对文件是否存在及将执行的操作。</p>';
    const lines = rows.map(row => {
      const kind = row.kind === "added" ? "add" : row.kind === "removed" ? "del" : "eq";
      const change = { add: "+", del: "−", eq: "" }[kind];
      return `<tr class="transaction-line ${kind}"><td class="diff-number">${row.oldLine ?? ""}</td><td class="diff-number">${row.newLine ?? ""}</td><td class="diff-operation">${change}</td><td><code>${esc(row.text.replace(/\r?\n$/, ""))}</code></td></tr>`;
    }).join("");
    return `<p class="transaction-legend"><span class="diff-add-label">+ 新增</span><span class="diff-del-label">− 移除</span><span>空白为保留</span></p>
      <div class="transaction-diff"><table aria-label="规则正文差异">
        <colgroup><col class="diff-gutter"><col class="diff-gutter"><col class="diff-sign"><col></colgroup>
        <thead><tr><th scope="col">${esc(original)}行号</th><th scope="col">${esc(result)}行号</th><th scope="col">变动</th><th scope="col">规则正文</th></tr></thead>
        <tbody>${lines}</tbody>
      </table></div>`;
  }

  const actionLabels = {
    compile: "确认写入", overwrite: "保留外部版并覆写", absorb: "确认吸收",
    reconcile: "确认更新局部拼图", repair: "确认修复标记", "merge-team": "确认并入团队原文",
    detach: "确认解除管理",
  };
  const actionPath = {
    compile: "/files/write", overwrite: "/files/resolve-conflict", absorb: "/files/resolve-conflict",
    reconcile: "/files/resolve-conflict", repair: "/files/repair-marker", "merge-team": "/files/write",
    detach: "/files/detach",
  };

  function confirmTransaction(title, description, submit, label = "确认") {
    const op = operationId();
    openModal(title, description, `<button type="button" class="btn" id="tx-cancel">返回</button>
      <button type="button" class="btn btn-stamp" id="tx-confirm">${esc(label)}</button>`);
    document.getElementById("tx-cancel").onclick = closeModal;
    document.getElementById("tx-cancel").focus();
    document.getElementById("tx-confirm").onclick = async event => {
      const button = event.currentTarget;
      button.disabled = true;
      try { await submit(op); }
      catch (error) {
        button.disabled = ["WORKSPACE_STALE", "PREVIEW_STALE", "EXTERNAL_MODIFIED", "BASE_CHANGED", "DEPENDENCY_PENDING"].includes(error.code);
        const notice = document.createElement("p");
        notice.className = "transaction-error";
        notice.setAttribute("role", "alert");
        notice.textContent = error.message;
        document.getElementById("modal-main").prepend(notice);
        live.contexts = {};
        refreshCurrentContext();
      }
    };
  }

  function planDescription(plan, path, resultLabel) {
    const before = plan.observedVersion?.kind === "missing" ? "文件缺失" : "文件存在";
    const after = plan.resultVersion?.kind === "missing" ? "文件缺失" : "文件存在";
    return `<p class="transaction-path"><code>${displayPathHtml(path)}</code> · ${before} → ${after}</p>${sourceNotices(plan.preview)}${liveDiff(plan.diff, "当前本地", resultLabel)}`;
  }

  async function afterTransaction(message) {
    closeModal();
    toast(message);
    await live.refresh();
  }

  async function previewFileRestore(target, id, observedVersion) {
    await live.flush();
    const body = { scope: "file", targetId: target.targetId, revision: live.revision, observedVersion };
    const plan = await post(`/snapshots/${id}/preview-restore`, body);
    confirmTransaction("撤回本次写入", planDescription(plan, target.path, "恢复后"), async op => {
      await post(`/snapshots/${id}/restore`, { previewToken: plan.previewToken, operationId: op });
      await afterTransaction("已恢复写入前的规则文件");
    }, "确认撤回");
  }

  async function previewAction(key, action, fields = {}) {
    await live.flush();
    const target = live.targets[key];
    if (!target?.writeAvailable || target.owner !== key) throw new Error("该目标当前提供只读预览");
    const body = { targetId: target.targetId, revision: live.revision, action, ...fields };
    const url = action === "merge-team" ? `/projects/${encodeURIComponent(key.split(":")[1])}/sync-base` : "/files/compile-preview";
    const plan = await post(url, body);
    const samePlan = await request("/files/diff?previewToken=" + encodeURIComponent(plan.previewToken));
    const firstSharedWrite = target.sharedGemini && !samePlan.hadManagedRules;
    const sharedHelp = target.sharedGemini ? `
      <p class="patch-help">此文件由 Antigravity 和 Gemini CLI 共用。本次按 ${esc(state.agentConfigs[key.slice(6)].name)} 的组合生成，写入前会保存文件快照。</p>
      ${firstSharedWrite ? '<p class="explain-box">本次会用下方组合稿接入现有规则正文。请先核对所有删除和新增，原始字节可从快照恢复。</p>' : ""}
      ` : "";
    confirmTransaction(target.sharedGemini && action === "compile" ? "写入共用 GEMINI.md" : actionLabels[action],
      sharedHelp + planDescription(samePlan, target.path), async op => {
      const result = await post(actionPath[action], { previewToken: plan.previewToken, operationId: op });
      if (target.sharedGemini && ["compile", "overwrite"].includes(action) && result.status === "written") {
        await live.refresh();
        openModal("已写入共用 GEMINI.md",
          `<p class="transaction-path"><code>${displayPathHtml(target.path)}</code></p><p>写入前快照已保存，可审阅撤回。</p>`,
          '<button class="btn btn-outline" type="button" id="shared-write-undo">撤回本次写入</button><button class="btn btn-stamp" type="button" id="shared-write-done">完成</button>');
        document.getElementById("shared-write-done").onclick = closeModal;
        document.getElementById("shared-write-undo").onclick = () => guarded(() =>
          previewFileRestore(target, result.snapId, result.version));
        return;
      }
      await afterTransaction(action === "detach" ? "已解除管理" : result.status === "written" ? "规则文件已写入" : "已确认当前文件版本");
    }, actionLabels[action]);
  }

  async function openLiveConflict(key) {
    await live.flush();
    const target = live.targets[key];
    if (!target?.writeAvailable) throw new Error("该目标当前提供只读预览");
    const data = await request("/files/conflict?targetId=" + encodeURIComponent(target.targetId));
    const version = { observedVersion: data.observedVersion };
    if (data.error?.code === "MARKER_CORRUPTED") {
      openModal("修复受控区块标记",
        `<p class="explain-box">补齐独立行上的 start 和 end 标记。提交前会检查正文是否逐字节一致。</p>
        <textarea id="tx-marker-body" class="big-editor" aria-label="修复后的规则正文" rows="13"></textarea>`,
        '<button type="button" class="btn btn-stamp" id="tx-marker-preview">审阅修复差异</button>');
      const editor = document.getElementById("tx-marker-body");
      editor.value = data.text || "";
      const originalBody = editor.value;
      document.getElementById("tx-marker-preview").onclick = () => guarded(() => {
        // Textarea exposes LF. Preserve the byte-level line endings of every original non-marker line.
        const originalLines = (data.text || "").match(/[^\n]*\n|[^\n]+$/g) || [];
        const normalized = originalBody.split("\n");
        const corrected = editor.value.split("\n");
        const marker = line => /^\uFEFF?<!-- prompt-manager:(start|end) -->[ \t]*$/.test(line);
        let source = 0;
        const output = corrected.map((line, idx) => {
          if (idx === corrected.length - 1 && line === "") return "";
          if (marker(line)) {
            const existing = originalLines[source];
            if (normalized[source] === line && existing !== undefined) { source++; return existing; }
            const nextEol = originalLines[source]?.endsWith("\r\n") ? "\r\n" : "\n";
            return line + (idx < corrected.length - 1 ? nextEol : "");
          }
          while (marker(normalized[source] || "") && source < originalLines.length) source++;
          if (normalized[source] === line && source < originalLines.length) return originalLines[source++];
          return line + (idx < corrected.length - 1 ? "\n" : "");
        }).join("");
        return previewAction(key, "repair", { ...version, corrected: output });
      });
      return;
    }
    const changes = data.review?.managedChanges || [];
    const canReconcile = changes.length > 0 && changes.every(change => change.kind !== "insert" && change.affected.length === 1);
    const edits = Object.values(Object.fromEntries(changes.filter(c => c.affected.length === 1).map(c => [c.affected[0], c])));
    openModal("审阅本地文件改动",
      `<p class="transaction-path"><code>${displayPathHtml(target.path)}</code></p>
      <p class="patch-help">以磁盘当前内容为准。需要应用工作区草稿时，请审阅新的差异。</p>
      ${data.error ? `<p class="transaction-error" role="alert">${esc(data.error.message)}</p>` : liveDiff(data.review?.lines, "上次确认", "当前本地")}
      ${canReconcile ? edits.map((c, index) =>
        `<label class="field-group">${c.kind === "delete" ? "停用受影响的拼图" : "替换为当前作用域私有正文"}<code>${esc(c.affected[0])}</code>
        ${c.kind === "delete" ? "" : `<textarea data-review-edit="${index}" rows="3">${esc(c.newLines.join("").trim())}</textarea>`}</label>`
      ).join("") : ""}`,
      `<button type="button" class="btn btn-stamp" id="tx-retain">查看本地文件</button>
      ${data.review && !data.review.ambiguous ? '<button type="button" class="btn" id="tx-absorb">吸收外部改动</button>' : ""}
      ${canReconcile ? '<button type="button" class="btn" id="tx-reconcile">审阅局部拼图更新</button>' : ""}
      ${data.review ? '<button type="button" class="btn btn-danger" id="tx-overwrite">备份并覆写</button>' : ""}`);
    document.getElementById("tx-retain").onclick = () => {
      closeModal();
      state.rightView = "whole";
      state.wholeSubView = "disk";
      renderDetailPane();
      if (live) {
        delete live.contexts[key];
        refreshCurrentContext();
      }
    };
    const overwrite = document.getElementById("tx-overwrite");
    if (overwrite) overwrite.onclick = () => guarded(() => previewAction(key, "overwrite", version));
    const absorb = document.getElementById("tx-absorb");
    if (absorb) absorb.onclick = () => guarded(() => previewAction(key, "absorb", version));
    const reconcile = document.getElementById("tx-reconcile");
    if (reconcile) reconcile.onclick = () => guarded(() => previewAction(key, "reconcile", {
      ...version, edits: edits.map((change, index) => ({ uid: change.affected[0],
        body: change.kind === "delete" ? null : document.querySelector(`[data-review-edit="${index}"]`).value })),
    }));
  }

  async function guarded(work) {
    try { await work(); }
    catch (error) { toast(error.message); }
  }

  async function openPieceSplit(uid) {
    await live.flush();
    const { pObj, isPriv } = resolvePieceByUid(uid);
    if (!pObj || !pObj.body.trim()) throw new Error("请先选中一块有正文的拼图");
    const baseRevision = live.revision;
    const location = isPriv ? {
      kind: "private", board: { kind: state.nav.kind, ...(state.nav.id ? { id: state.nav.id } : {}) }, uid,
    } : { kind: "shared", pieceId: pObj.id };
    const body = pObj.body;
    openModal("拆分拼图", `
      <form id="piece-split-form">
        <div class="field-group"><label for="piece-split-source">把光标放在拆分位置</label>
          <textarea id="piece-split-source" class="big-editor" rows="7" readonly></textarea>
          <button type="button" id="piece-split-point" class="btn btn-outline">设为拆分点</button>
        </div>
        <div class="two-col">
          <div class="field-group"><label for="piece-split-left">第一块名称</label><input id="piece-split-left" value="${esc(pObj.title)}（1）" required>
            <pre id="piece-split-left-body" class="source-pre split-preview"></pre></div>
          <div class="field-group"><label for="piece-split-right">第二块名称</label><input id="piece-split-right" value="${esc(pObj.title)}（2）" required>
            <pre id="piece-split-right-body" class="source-pre split-preview"></pre></div>
        </div>
        <p class="patch-help">两块按原顺序替换原引用，沿用各板的开关。拆分前自动保存一份全库快照。</p>
        <p id="piece-split-error" class="transaction-error" role="alert"></p>
        <button type="submit" class="btn btn-stamp" disabled>确认拆分</button>
      </form>`, '<button type="button" id="piece-split-cancel" class="btn">取消</button>');
    const form = document.getElementById("piece-split-form");
    const source = document.getElementById("piece-split-source");
    const submit = form.querySelector("button[type=submit]");
    const notice = document.getElementById("piece-split-error");
    let offset;
    source.value = body;
    document.getElementById("piece-split-cancel").onclick = closeModal;
    function setPoint(point) {
      const parts = [body.slice(0, point), body.slice(point)];
      const breaksCharacter = /[\uD800-\uDBFF]$/.test(parts[0]) && /^[\uDC00-\uDFFF]/.test(parts[1]);
      if (breaksCharacter || parts.some(part => !part.trim())) {
        offset = undefined;
        submit.disabled = true;
        document.getElementById("piece-split-left-body").textContent = "";
        document.getElementById("piece-split-right-body").textContent = "";
        notice.textContent = "请选择两个都有正文的完整字符边界。";
        return;
      }
      offset = byteLen(parts[0]);
      notice.textContent = "";
      document.getElementById("piece-split-left-body").textContent = parts[0];
      document.getElementById("piece-split-right-body").textContent = parts[1];
      submit.disabled = false;
    }
    document.getElementById("piece-split-point").onclick = () => setPoint(source.selectionStart);
    const paragraph = body.indexOf("\n\n");
    if (paragraph > 0 && body.slice(paragraph + 2).trim()) {
      source.setSelectionRange(paragraph + 2, paragraph + 2);
      setPoint(paragraph + 2);
    }
    form.onsubmit = async event => {
      event.preventDefault();
      if (offset === undefined || submit.disabled) return;
      submit.disabled = true;
      notice.textContent = "";
      try {
        const result = await post("/pieces/split", {
          baseRevision, location, offset,
          titles: [document.getElementById("piece-split-left").value, document.getElementById("piece-split-right").value],
        });
        if (!live.dirty && live.revision <= result.revision) {
          state.selectedUid = result.split.selection[0];
          state.rightView = "detail";
          live.applyBootstrap(result, { confirmed: true });
        } else live.confirmSave();
        if (form.isConnected) closeModal();
        toast("拆分已保存 · 两块新拼图");
      } catch (error) {
        notice.textContent = error.message;
        submit.disabled = error.code === "WORKSPACE_STALE";
      }
    };
  }

  function showAgent(id, pieceId) {
    state.nav = { kind: "agent", id };
    state.selectedUid = pieceId ? "lib:" + pieceId : null;
    state.rightView = "detail";
    renderAll();
  }

  async function saveAgentChange(form, change, pieceId) {
    const submit = form.querySelector("button[type=submit]");
    const notice = form.querySelector("[role=alert]");
    submit.disabled = true;
    notice.textContent = "";
    try {
      await live.flush();
      const result = await post("/agents/change", { baseRevision: live.revision, change });
      if (!live.dirty && live.revision <= result.revision) live.applyBootstrap(result);
      if (form.isConnected) closeModal();
      showAgent(result.agentId, pieceId);
    } catch (error) {
      notice.textContent = error.message;
    } finally {
      submit.disabled = false;
    }
  }

  function openCustomAgent({ id, pieceId } = {}) {
    const existing = state.agentConfigs[id];
    openModal(existing ? "自定义 Agent 设置" : "添加自定义 Agent", `
      <form id="custom-agent-form">
        <div class="field-group"><label for="custom-agent-name">Agent 名称</label>
          <input id="custom-agent-name" required maxlength="128" value="${esc(existing?.name || "")}"></div>
        ${existing ? `<div class="field-group"><label for="custom-project-file">项目规则相对路径</label>
          <input id="custom-project-file" value="${esc(existing.projectFile || "")}" placeholder="例如 rules/local.md"></div>
          <p class="transaction-path">用户规则 · ${displayPathHtml(existing.userFile) || "待登记"}</p>` : ""}
        <p class="patch-help">自定义 Agent 可编译预览和导出 Markdown。</p>
        <p class="transaction-error" role="alert"></p>
        <button class="btn btn-stamp" type="submit">${existing ? "保存 Agent 设置" : "创建 Agent"}</button>
      </form>`, '<button type="button" id="custom-agent-cancel" class="btn">返回</button>');
    document.getElementById("custom-agent-cancel").onclick = pieceId ? () => openImportAssignment(pieceId) : openManageAgentsModal;
    const form = document.getElementById("custom-agent-form");
    form.onsubmit = event => {
      event.preventDefault();
      const name = document.getElementById("custom-agent-name").value;
      const projectFile = document.getElementById("custom-project-file")?.value.trim() || null;
      saveAgentChange(form, existing ? { kind: "configure", agentId: id, name, projectFile } :
        { kind: "create", name, pieceId }, pieceId);
    };
    document.getElementById("custom-agent-name").focus();
  }

  function openPendingImports() {
    const entries = pendingImports();
    openModal("待归属的提示词", entries.map(([id, source]) => `<div class="ledger-row"><div>
      <strong>${esc(state.pieces[id].title)}</strong><p class="transaction-path"><code>${displayPathHtml(source.paths[0])}</code></p>
      </div><button type="button" class="btn btn-xs btn-outline" data-assign-pending="${id}">分配 Agent</button></div>`).join("") ||
      "<p>当前没有待归属的拼图。</p>", '<button type="button" class="btn" id="pending-done">关闭</button>');
    document.getElementById("pending-done").onclick = closeModal;
    document.querySelectorAll("[data-assign-pending]").forEach(button => {
      button.onclick = () => openImportAssignment(button.dataset.assignPending);
    });
  }

  function openImportAssignment(pieceId) {
    const piece = state.pieces[pieceId];
    if (!piece) return openPendingImports();
    openModal("分配规则来源", `<form id="assign-import-form">
      <p>${esc(piece.title)}</p>
      <div class="field-group"><label for="assign-import-agent">关联已有 Agent</label>
      <select id="assign-import-agent" required>
        <option value="">选择 Agent</option>
        ${Object.values(state.agentConfigs).map(cfg => `<option value="${cfg.id}">${esc(cfg.name)}</option>`).join("")}
      </select></div>
      <p class="transaction-error" role="alert"></p>
      <button class="btn btn-stamp" type="submit">确认归属</button>
    </form>`, '<button type="button" id="assign-import-back" class="btn">返回</button><button type="button" id="assign-import-create" class="btn btn-outline">添加自定义 Agent</button>');
    document.getElementById("assign-import-back").onclick = openPendingImports;
    document.getElementById("assign-import-create").onclick = () => openCustomAgent({ pieceId });
    const form = document.getElementById("assign-import-form");
    form.onsubmit = event => {
      event.preventDefault();
      const agentId = document.getElementById("assign-import-agent").value;
      saveAgentChange(form, { kind: "assign-import", agentId, pieceId }, pieceId);
    };
  }

  function showImportResult(ids) {
    const groups = new Map();
    for (const id of ids) {
      const source = state.importedSources[id];
      if (!source) continue;
      const scopes = [...source.agents, ...(source.global ? ["global"] : [])];
      for (const scope of scopes.length ? scopes : ["pending"]) {
        const group = groups.get(scope) || [];
        group.push(id);
        groups.set(scope, group);
      }
    }
    openModal("查看导入结果", `<p class="patch-help">已保存 ${ids.length} 块拼图。</p>${[...groups].map(([scope, pieces]) =>
      `<div class="ledger-row"><span>${esc(state.agentConfigs[scope]?.name || (scope === "global" ? "全局通用基线" : "待归属"))} · ${pieces.length} 块</span>
        <button type="button" class="btn btn-xs btn-outline" data-import-jump="${scope}">打开</button></div>`
    ).join("")}`, '<button type="button" class="btn" id="import-result-done">完成</button>');
    document.getElementById("import-result-done").onclick = closeModal;
    document.querySelectorAll("[data-import-jump]").forEach(button => {
      button.onclick = () => {
        const scope = button.dataset.importJump;
        if (scope === "pending") return openPendingImports();
        closeModal();
        if (scope === "global") {
          state.nav = { kind: "global", id: null };
          state.selectedUid = "lib:" + groups.get(scope)[0];
          state.rightView = "detail";
          renderAll();
        } else showAgent(scope, groups.get(scope)[0]);
      };
    });
  }

  async function openRuleImport(pickFile = false) {
    if (!live?.ready || live.recovery) return;
    openModal("导入本机规则", `<p id="rule-import-loading" role="status">${pickFile ? "请选择规则文件…" : "正在识别本机规则文件…"}</p>`, "");
    const loading = document.getElementById("rule-import-loading");
    let data;
    try {
      await live.flush();
      data = await post(pickFile ? "/rule-import/pick-file" : "/rule-import/scan", {});
    } catch (error) {
      if (loading.isConnected && !veil.hidden) loading.textContent = error.message;
      return;
    }
    if (!loading.isConnected || veil.hidden) return;
    if (data.cancelled) return openRuleImport();
    const enabledAgents = activeAgentConfigs(state);
    const inheritedProjects = Object.values(state.projects).filter(project => project.enabledAgents.some(id => state.agentConfigs[id]?.enabled));
    const impact = [
      enabledAgents.length ? `Agent：${enabledAgents.map(cfg => cfg.name).join("、")}` : "暂无启用的 Agent",
      inheritedProjects.length ? `项目：${inheritedProjects.map(project => project.name).join("、")}` : "",
    ].filter(Boolean).join(" · ");
    const rows = data.rows.map(row => {
      const paths = row.paths.map(path => `<code>${displayPathHtml(path)}</code>`).join("");
      const title = esc(pathName(row.paths[0]));
      return `<div class="import-row" data-import-name="${title}">
        ${row.id === null ? `<strong>${title}</strong> <small>已导入</small>` :
          `<label><input type="checkbox" name="import-rule" value="${row.id}" checked> <strong>${title}</strong></label>`}
        <p class="import-scopes">${esc(importScopes(row))}${row.agents.length + Number(row.global) > 1 ? " · 共用一块拼图" : ""}</p>
        ${row.id === null ? "" : row.global ? `<label class="import-scopes"><input type="checkbox" name="import-global" value="${row.id}" checked> 加入全局草稿</label>
          <p class="import-scopes">影响范围 · ${esc(impact)}</p>` : `<p class="import-scopes">${row.agents.length ? "沿用本地来源，已识别规则默认启用" : "入库后进入待归属"}</p>`}
        ${row.shadowedAgents?.length ? `<p class="import-scopes">${esc(row.shadowedAgents.map(id => state.agentConfigs[id]?.name || id).join("、"))} · 存在优先覆盖文件或加载状态待核对，暂保持停用</p>` : ""}
        <div class="import-paths">${paths}</div>
        ${row.body === null ? "" : `<details><summary>查看将导入的正文</summary><pre class="source-pre">${esc(row.body)}</pre></details>`}
      </div>`;
    }).join("");
    const skipped = data.skipped.length ? `<details class="import-origin">
      <summary>跳过 ${data.skipped.length} 项</summary>
      ${data.skipped.map(row => `<p class="transaction-path"><code>${displayPathHtml(row.path)}</code> · ${esc(row.reason)}</p>`).join("")}
    </details>` : "";
    const previousIds = [...new Set(data.rows.flatMap(row => row.pieceIds || [row.pieceId]).filter(Boolean))];
    openModal("导入本机规则", `<p class="patch-help">每个文件创建一块拼图。确认导入只保存工作区草稿。</p>
      <div id="rule-import-list">${rows || "<p>未找到可导入的本机规则文件。</p>"}</div>${skipped}
      <p id="rule-import-error" class="transaction-error" role="alert"></p>`,
    '<button type="button" class="btn" id="rule-import-close">关闭</button>' +
    '<button type="button" class="btn" id="rule-import-pick">选择其他文件…</button>' +
    '<button type="button" class="btn" id="rule-import-rescan">重新扫描</button>' +
    (previousIds.length ? '<button type="button" class="btn" id="rule-import-history">查看已导入</button>' : "") +
    (data.scanToken ? '<button type="button" class="btn btn-stamp" id="rule-import-confirm">确认导入</button>' : ""));
    document.getElementById("rule-import-close").onclick = closeModal;
    document.getElementById("rule-import-rescan").onclick = () => openRuleImport();
    const picker = document.getElementById("rule-import-pick");
    picker.onclick = () => openRuleImport(true);
    const history = document.getElementById("rule-import-history");
    if (history) history.onclick = () => showImportResult(previousIds);
    const confirm = document.getElementById("rule-import-confirm");
    if (!confirm) return;
    const form = document.getElementById("rule-import-list");
    const selected = () => [...form.querySelectorAll('[name="import-rule"]:checked')].map(input => Number(input.value));
    let submitting = false;
    const update = () => {
      const count = selected().length;
      confirm.disabled = submitting || !count;
      confirm.textContent = count ? `导入 ${count} 块拼图` : "请选择规则文件";
      const included = new Set(selected());
      form.querySelectorAll('[name="import-global"]').forEach(input => { input.disabled = submitting || !included.has(Number(input.value)); });
    };
    form.onchange = update;
    update();
    confirm.onclick = async () => {
      const selectedIds = selected();
      const globalIds = [...form.querySelectorAll('[name="import-global"]:checked')]
        .map(input => Number(input.value)).filter(id => selectedIds.includes(id));
      submitting = true;
      update();
      const rescan = document.getElementById("rule-import-rescan");
      const error = document.getElementById("rule-import-error");
      rescan.disabled = true;
      picker.disabled = true;
      if (history) history.disabled = true;
      error.textContent = "";
      try {
        const result = await post("/rule-import/confirm", { scanToken: data.scanToken, selectedIds, globalIds });
        if (!live.dirty && live.revision <= result.revision) {
          state.selectedUid = "lib:" + result.importedIds[0];
          state.rightView = "detail";
          live.applyBootstrap(result);
        }
        if (form.isConnected && !veil.hidden) showImportResult(result.importedIds);
        toast(`已导入 ${result.importedIds.length} 块拼图`);
      } catch (failure) {
        error.textContent = failure.message;
      } finally {
        submitting = false;
        rescan.disabled = false;
        picker.disabled = false;
        if (history) history.disabled = false;
        if (form.isConnected) update();
      }
    };
  }

  async function openLiveWrite(key) {
    if (!key) return openLiveBatch(activeAgentConfigs(state).map(cfg => agentKey(cfg.id)));
    if (!live.ready || live.recovery) return;
    if (!live.targets[key] && key.startsWith("agent:")) return openLiveRegistration(key.slice(6));
    try {
      return await previewAction(key, "compile");
    } catch (error) {
      if (["EXTERNAL_MODIFIED", "MARKER_CORRUPTED"].includes(error.code)) return openLiveConflict(key);
      if (error.code === "BASE_CHANGED") {
        const data = await request("/files/context?key=" + encodeURIComponent(key));
        return previewAction(key, "merge-team", { observedVersion: data.teamVersion });
      }
      throw error;
    }
  }

  async function currentComposition() {
    const key = currentPhysicalKey(state);
    await live.flush();
    if (!key) return compositionText(compositionSegments());
    const data = await live.context(key);
    if (!data?.preview) throw new Error(data?.error?.message || "当前无可导出的组合稿");
    return compositionText(compositionSegments(compileByKey(state, key)));
  }

  async function exportComposition() {
    const text = await currentComposition();
    if (!text) throw new Error("组合稿为空，请先启用需要保存的拼图。");
    const key = currentPhysicalKey(state);
    const name = key ? compileByKey(state, key).label : "全局通用基线";
    const url = URL.createObjectURL(new Blob([text + "\n"], { type: "text/markdown;charset=utf-8" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = (name.replace(/[<>:"/\\|?*\u0000-\u001f]/g, "-").replace(/[. ]+$/, "") || "组合") + ".md";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  async function openLocalSave(key) {
    await live.flush();
    if (!key) {
      const keys = activeAgentConfigs(state).map(cfg => agentKey(cfg.id));
      if (keys.some(key => live.targets[key]?.writeAvailable)) return openLiveBatch(keys);
      openModal("保存全局规则", "<p>全局规则通过 Agent 的规则文件生效。请打开一个 Agent 并完成首次保存。</p>",
        '<button type="button" class="btn" id="local-save-close">关闭</button><button type="button" class="btn btn-outline" id="local-save-export">导出组合 Markdown</button>');
      document.getElementById("local-save-close").onclick = closeModal;
      document.getElementById("local-save-export").onclick = () => guarded(exportComposition);
      return;
    }

    const target = live.targets[key];
    const [, scope, projectAgent] = key.split(":");
    const aid = projectAgent || scope;
    if (!state.agentConfigs[aid]?.enabled) throw new Error("请先在 Agent 管理中启用此 Agent。");
    const agentScope = key.startsWith("agent:");
    const checkShared = agentScope && ["antigravity", "gemini_cli"].includes(aid) && !target?.sharedGemini;
    const data = !target || checkShared ? await request("/files/context?key=" + encodeURIComponent(key)) : null;
    if (data?.sharedGeminiAvailable) {
      try {
        live.applyBootstrap(await post("/targets/use-shared-gemini", {
          baseRevision: live.revision, agentId: aid, observedVersion: data.observedVersion,
        }));
        return openLiveWrite(live.targets[key].owner);
      } catch (error) {
        delete live.contexts[key];
        refreshCurrentContext();
        throw error;
      }
    }
    if (target?.writeAvailable) return openLiveWrite(target.owner);
    if (target) throw new Error("当前规则目标不可写。请核对文件路径与 Agent 状态。");

    if (agentScope && data?.detectedDirectory) {
      live.applyBootstrap(await post("/targets/register", {
        baseRevision: live.revision, agentId: aid, directory: data.detectedDirectory,
        detectedPath: data.nativeSourcePath,
      }));
      return openLiveWrite(live.targets[key].owner);
    }
    return openLiveRegistration(agentScope ? aid : null, agentScope ? null : state.projects[scope], key);
  }

  async function openLiveBatch(keys = allPhysicalKeys(state)) {
    await live.flush();
    const targets = keys.map(key => live.targets[key]).filter(t => t?.writeAvailable);
    const ids = [...new Set(targets.map(t => t.targetId))];
    if (!ids.length) throw new Error("请先登记可写规则目标");
    const batch = await post("/files/plan-batch", { revision: live.revision, targetIds: ids });
    const body = batch.items.map(item => {
      const target = targets.find(t => t.targetId === item.targetId);
      return item.plan ? `<details class="transaction-plan"><summary>${displayPathHtml(target.path)}${item.plan.changed ? "" : " · 无正文变化"}</summary>${planDescription(item.plan, target.path)}</details>` :
        `<p class="transaction-error">${displayPathHtml(target.path)} · ${esc(item.error.message)}</p>`;
    }).join("");
    confirmTransaction("按依赖顺序同步", body, async op => {
      const result = await post("/files/write-batch", { planToken: batch.planToken, operationId: op });
      await live.refresh();
      const table = result.items.map(item => `<p class="ledger-row">${displayPathHtml(targets.find(t => t.targetId === item.targetId)?.path)} ·
        ${esc(({ written: "已写入", alreadyApplied: "已一致", failed: "失败", skipped: "已跳过" })[item.status])}
        ${item.error ? " · " + esc(item.error.message) : ""}</p>`).join("");
      openModal("批量同步结果", table, '<button class="btn" type="button" id="tx-batch-close">完成</button>');
      document.getElementById("tx-batch-close").onclick = closeModal;
    }, "确认同步");
  }

  async function openLiveRegistration(agentId = null, project = null, saveKey = null) {
    if (!live.ready || live.recovery) return;
    await live.flush();
    const projectAgent = project && saveKey ? state.agentConfigs[saveKey.split(":").at(-1)] : null;
    const checked = projectAgent ? [projectAgent.id] : project?.enabledAgents || ["codex", "claude"];
    const agents = projectAgent ? [projectAgent] : activeAgentConfigs(state);
    const cfg = state.agentConfigs[agentId];
    const data = agentId && !live.targets[agentKey(agentId)] ? await live.context(agentKey(agentId)) : null;
    const auto = data?.detectedDirectory;
    const existingDirectory = project && Object.keys(live.targets).some(key => key.startsWith(`proj:${project.id}:`)) ? project.dir : null;
    openModal(agentId ? `设置 ${cfg.name} 规则文件` : project ? "设置项目规则目标" : "登记新项目", `
      <div class="field-group"><label for="reg-path">规则文件目录</label><input id="reg-path" readonly value="${displayPathHtml(auto || existingDirectory || "")}">
      ${existingDirectory ? "" : `<button class="btn btn-outline" type="button" id="reg-pick">${auto ? "选择其他文件夹…" : "选择文件夹…"}</button>`}</div>
      <p id="reg-probe" aria-live="polite"></p>
      ${agentId ? (cfg.custom || !cfg.userFile ? `<div class="field-group"><label for="reg-user-file">目录内的规则文件名</label>
        <input id="reg-user-file" placeholder="rules.md" value="${esc(pathName(data?.nativeSourcePath || cfg.userFile))}"></div>` :
        `<p class="explain-box">${auto ? "已自动识别" : "将使用"} <code>${auto ? displayPathHtml(data.nativeSourcePath) : esc(pathName(cfg.userFile))}</code>。确认路径后仍需审阅写入差异。</p>`) :
        `<div class="field-group"><label for="reg-name">项目名称</label><input id="reg-name" value="${esc(project?.name || "")}" ${project ? "readonly" : ""}></div>
        <fieldset class="agent-check-grid"><legend>登记的 Agent</legend>
        ${agents.map(a => `<label><input type="checkbox" name="reg-agent" value="${esc(a.id)}" ${checked.includes(a.id) ? "checked" : ""} ${projectAgent ? "disabled" : ""}> ${esc(a.name)}</label>`).join("")}</fieldset>`}
      ${projectAgent && !projectAgent.projectFile ? '<div class="field-group"><label for="reg-project-file">项目内的规则文件路径</label><input id="reg-project-file" placeholder="rules.md"></div>' : ""}
      `, '<button type="button" class="btn" id="reg-cancel">取消</button><button type="button" class="btn btn-stamp" id="reg-submit" disabled>确认路径</button>');
    document.getElementById("reg-cancel").onclick = closeModal;
    const choose = document.getElementById("reg-pick");
    const submit = document.getElementById("reg-submit");
    const message = document.getElementById("reg-probe");
    const userFile = document.getElementById("reg-user-file");
    const projectFile = document.getElementById("reg-project-file");
    let selection = auto ? { directory: auto, detectedPath: data.nativeSourcePath } : existingDirectory ? { directory: existingDirectory } : null;
    const update = () => { submit.disabled = !selection || (!selection.detectedPath && Boolean(userFile && !userFile.value.trim())) || Boolean(projectFile && !projectFile.value.trim()); };
    if (userFile) userFile.oninput = update;
    if (projectFile) projectFile.oninput = update;
    update();
    if (choose) choose.onclick = () => guarded(async () => {
      choose.disabled = true;
      submit.disabled = true;
      try {
        const picked = await post("/system/pick-directory");
        if (picked.cancelled) { message.textContent = "已取消选择。"; return; }
        const probe = await post("/system/probe-project", { ticket: picked.ticket });
        selection = { ticket: picked.ticket, directory: probe.directory };
        document.getElementById("reg-path").value = displayPath(probe.directory);
        const name = document.getElementById("reg-name");
        if (name && !name.value.trim()) name.value = probe.proposedName;
        message.textContent = probe.candidates.length ?
          "发现规则文件：" + probe.candidates.map(id => state.agentConfigs[id]?.name || id).join("、") : "目录内暂无已识别的规则文件。";
        update();
      } finally { choose.disabled = false; update(); }
    });
    submit.onclick = () => guarded(async () => {
      if (!selection) return;
      submit.disabled = true;
      try {
        const data = await post("/targets/register", {
          ...selection, baseRevision: live.revision,
          ...(agentId ? { agentId, ...(userFile && !selection.detectedPath ? { userFileName: userFile.value.trim() } : {}) } : {
            projectId: project?.id,
            ...(projectFile ? { projectFileName: projectFile.value.trim() } : {}),
            name: document.getElementById("reg-name").value.trim(),
            agentIds: [...document.querySelectorAll('[name="reg-agent"]:checked')].map(input => input.value),
          }),
        });
        const row = data.targets.find(t => t.targetId === data.registeredIds[0]);
        if (row?.owner.startsWith("proj:")) {
          state.nav = { kind: "project", id: row.owner.split(":")[1] };
          state.selectedUid = null;
        }
        live.applyBootstrap(data);
        closeModal();
        if (saveKey && live.targets[saveKey]) return openLiveWrite(live.targets[saveKey].owner);
        toast("规则目标已登记");
      } finally { update(); }
    });
  }

  async function openLiveSnapshots(scope = currentPhysicalKey(state) ? "file" : "global") {
    if (!live.recovery) await live.flush();
    const key = currentPhysicalKey(state);
    const target = live.targets[key];
    const modes = live.recovery ? ["workspace"] : target ? ["file", "global", "workspace"] : ["global", "workspace"];
    if (!modes.includes(scope)) scope = modes[0];
    const query = { scope, ...(scope === "file" ? { targetId: target.targetId } : {}) };
    const suffix = "?" + new URLSearchParams(query);
    const { items } = await request("/snapshots" + suffix);
    const modeName = { file: "当前文件", global: "全局基线", workspace: "全库" };
    openModal("快照与版本回滚", `
      <div class="modal-tabs">${modes.map(mode => `<button type="button" class="modal-tab ${mode === scope ? "active" : ""}" data-live-scope="${mode}">${modeName[mode]}</button>`).join("")}</div>
      ${live.recovery ? "" : '<div class="snap-create-bar"><input id="live-snap-note" placeholder="快照备注"><button type="button" class="btn btn-stamp" id="live-snap-create">新建快照</button></div>'}
      <div>${items.map(row => `<div class="ledger-row"><div><strong>${esc(row.note || ({ origin: "初版原件", automatic: "自动快照", manual: "手动快照", rescue: "抢救快照" })[row.kind])}</strong>
      <small>${esc(new Date(row.createdAtMs).toLocaleString())}</small></div><div>
      <button type="button" class="btn btn-xs" data-live-snap-view="${row.id}">查看</button>
      ${scope !== "file" || target.writeAvailable ? `<button type="button" class="btn btn-xs btn-outline" data-live-snap-restore="${row.id}">预览恢复</button>` : ""}</div></div>`).join("") || '<p>此范围暂无快照。</p>'}</div>
      <pre id="live-snap-body" class="source-pre" hidden></pre>`,
      `${scope === "file" && target.writeAvailable && !target.sharedGemini ? '<button type="button" class="btn btn-danger" id="live-detach">解除管理…</button>' : ""}
      <button type="button" class="btn" id="live-snap-close">关闭</button>`);
    document.getElementById("live-snap-close").onclick = closeModal;
    for (const button of document.querySelectorAll("[data-live-scope]")) {
      button.onclick = () => guarded(() => openLiveSnapshots(button.dataset.liveScope));
    }
    const create = document.getElementById("live-snap-create");
    if (create) create.onclick = () => guarded(async () => {
      await live.flush();
      await post("/snapshots", { ...query, revision: live.revision, note: document.getElementById("live-snap-note").value });
      await openLiveSnapshots(scope);
    });
    for (const button of document.querySelectorAll("[data-live-snap-view]")) {
      button.onclick = () => guarded(async () => {
        const value = await request(`/snapshots/${button.dataset.liveSnapView}${suffix}`);
        const pre = document.getElementById("live-snap-body");
        pre.hidden = false;
        pre.textContent = value.configuration ? JSON.stringify(value.configuration, null, 2) : (value.text ?? "文件原先缺失或正文无法显示。");
      });
    }
    for (const button of document.querySelectorAll("[data-live-snap-restore]")) {
      button.onclick = () => guarded(async () => {
        if (!live.recovery) await live.flush();
        const id = button.dataset.liveSnapRestore;
        const source = scope === "file" ? await request("/files/conflict?targetId=" + encodeURIComponent(target.targetId)) : null;
        const plan = await post(`/snapshots/${id}/preview-restore`, { ...query, revision: live.revision, observedVersion: source?.observedVersion });
        const description = scope === "file" ? planDescription(plan, target.path, "恢复后") :
          `<p>恢复${modeName[scope]}草稿，规则文件可随后审阅并同步。</p>
          <p>关联目标 ${plan.affectedTargets.map(esc).join("、") || "无"}。</p>
          <pre class="source-pre transaction-config">${esc(JSON.stringify(plan.configuration, null, 2))}</pre>`;
        confirmTransaction("确认恢复快照", description, async op => {
          await post(`/snapshots/${id}/restore`, { previewToken: plan.previewToken, operationId: op });
          await afterTransaction("已恢复快照");
        }, "确认恢复");
      });
    }
    const detach = document.getElementById("live-detach");
    if (detach) detach.onclick = () => guarded(async () => {
      const latest = await request("/files/conflict?targetId=" + encodeURIComponent(target.targetId));
      await previewAction(key, "detach", { observedVersion: latest.observedVersion });
    });
  }

  document.getElementById("btn-toggle-lib").onclick = () => {
    state.libVisible = !state.libVisible;
    document.getElementById("work-grid").classList.toggle("lib-hidden", !state.libVisible);
  };
  document.getElementById("btn-sound").onclick = () => { soundOn = !soundOn; document.getElementById("btn-sound").textContent = soundOn ? "声效 · 开" : "声效 · 关"; if (soundOn) tone("snap"); live?.changed(); };
  document.getElementById("btn-theme").onclick = () => {
    const r = document.documentElement;
    const dark = r.dataset.theme !== "dark";
    r.dataset.theme = dark ? "dark" : "light";
    document.getElementById("btn-theme").textContent = dark ? "暖石" : "墨色";
    live?.changed();
  };
  document.getElementById("btn-new-piece").onclick = openNewPieceModal;
  document.getElementById("btn-split").onclick = openSplitModal;
  document.getElementById("btn-import-local").onclick = () => openRuleImport();
  document.getElementById("btn-snaps").onclick = () => live ? guarded(() => openLiveSnapshots()) : openSnapshotsModal("current");
  document.getElementById("btn-batch").onclick = () => live ? guarded(() => openLiveBatch()) : openBatchSyncModal();
  document.getElementById("btn-write").onclick = () => {
    if (live) return guarded(() => openLocalSave(currentPhysicalKey(state)));
    if (state.nav.kind === "global") {
      const keys = activeAgentConfigs(state).map((a) => agentKey(a.id)).filter((k) => isKeyDirty(k));
      if (keys.length) openBatchSyncModal(keys);
    } else writePhysicalKey(currentPhysicalKey(state), false);
  };
  document.getElementById("btn-pause").onclick = () => {
    if (state.nav.kind === "agent") {
      const ag = state.agentStates[state.nav.id]; ag.paused = !ag.paused; tone(ag.paused ? "detach" : "snap");
    } else if (state.nav.kind === "project") {
      const p = state.projects[state.nav.id]; p.paused = !p.paused; tone(p.paused ? "detach" : "snap");
    }
    renderAll();
  };
  document.getElementById("btn-add-priv").onclick = () => {
    const uid = "u" + (++state.seq);
    currentOwnItems().push({ uid, enabled: true, priv: { id: uid, layer: state.nav.kind,
      title: "私有临时拼图", body: "## 临时局部约定\n- 仅用于当前位置的局部提示词。" } });
    state.selectedUid = uid; state.justSnappedUid = uid; state.rightView = "detail";
    tone("snap"); renderAll(); document.getElementById("det-title")?.focus();
  };
  let librarySearchTimer;
  bindTextInput(document.getElementById("lib-search"), e => {
    state.search = e.target.value;
    clearTimeout(librarySearchTimer);
    if (!e.isComposing) librarySearchTimer = setTimeout(() => scheduleContextPaint(LIB_PAINT), 110);
  });
  document.getElementById("layer-tabs").onclick = (e) => {
    const b = e.target.closest("[data-layer]"); if (!b) return;
    state.layerFilter = b.dataset.layer;
    document.querySelectorAll("#layer-tabs .layer-tab").forEach((x) => x.classList.toggle("active", x === b));
    renderLibrary();
  };
  document.getElementById("detail-tabs").onclick = (e) => {
    const b = e.target.closest("[data-view]"); if (!b) return;
    captureCurrentScrolls();
    state.rightView = b.dataset.view; renderDetailPane();
    if (live) refreshCurrentContext();
  };
  document.getElementById("btn-copy").onclick = async () => {
    const key = currentPhysicalKey(state);
    return guarded(async () => {
      const text = live ? await currentComposition() : key ? compileByKey(state, key).fullText : compositionText(compositionSegments());
      await navigator.clipboard.writeText(text);
      toast("已复制组合 Markdown");
    });
  };
  document.getElementById("btn-export").onclick = () => guarded(exportComposition);

  document.getElementById("btn-guard-menu").hidden = document.documentElement.dataset.devDemo !== "true";
  const gMenu = document.getElementById("guard-menu");
  document.getElementById("btn-guard-menu").onclick = (e) => { e.stopPropagation(); gMenu.hidden = !gMenu.hidden; };
  document.addEventListener("click", () => { gMenu.hidden = true; });
  gMenu.onclick = (e) => {
    const b = e.target.closest("[data-sim]"); if (!b) return;
    gMenu.hidden = true;
    const act = b.dataset.sim;
    if (act === "git-pull") {
      state.nav = { kind: "project", id: "proj-desktop" };
      state.projects["proj-desktop"].activeAgentId = "codex";
      state.projects["proj-desktop"].pendingBaseUpdate = state.projects["proj-desktop"].baseContentByFile["AGENTS.md"] + "\n- [团队新增] 所有本地接口必须校验 Origin 与随机 Token。";
      toast("已模拟 git pull 更新桌面工具的原 AGENTS.md"); renderAll();
    } else if (act === "ext-conflict") {
      if (state.nav.kind === "global") state.nav = { kind: "project", id: "proj-desktop" };
      const k = currentPhysicalKey(state);
      state.extConflict[k] = (state.disk[k] || "") + "\n# [VS Code 外部新增]\n- 外部手加的一条本地规则。\n";
      state.rightView = "diff"; toast("已模拟外部改动；点击右上角「处理外部冲突」查看拦截"); renderAll();
    } else if (act === "bad-marker") {
      state.nav = { kind: "agent", id: "codex" }; state.agentStates.codex.markerCorrupted = true;
      toast("已切至 Codex 用户级文件并模拟注释标记残缺"); renderAll();
    } else if (act === "reset") {
      state = createInitialState(); toast("已重置全部示例数据"); renderAll();
    }
  };

  document.getElementById("app-layout").addEventListener("click", (e) => {
    if (e.target.closest("[data-import-local]")) { openRuleImport(); return; }
    if (e.target.closest("#btn-pending-imports")) { openPendingImports(); return; }
    const editor = e.target.closest("[data-edit-agent]");
    if (editor) { openCustomAgent({ id: editor.dataset.editAgent }); return; }
    if (e.target.closest("[data-create-piece]")) { openNewPieceModal(); return; }
    const model = e.target.closest("[data-edit-model]");
    if (model) { patchPanel.editModel(model.dataset.editModel); return; }
    const ruleTarget = e.target.closest("[data-rule-target]");
    if (ruleTarget) { guarded(() => openLiveRegistration(ruleTarget.dataset.ruleTarget)); return; }
    const navBtn = e.target.closest("[data-nav]");
    if (navBtn) {
      const [kind, id] = navBtn.dataset.nav.split(":");
      state.nav = { kind, id }; state.selectedUid = null; tone("tick"); renderAll(false); return;
    }
    if (e.target.closest("#btn-manage-agents")) { openManageAgentsModal(); return; }
    if (e.target.closest("#btn-nav-new-proj")) { openNewProjectModal(); return; }
    if (e.target.closest("#btn-proj-settings")) { openProjectSettingsModal(); return; }

    const pa = e.target.closest("[data-switch-proj-agent]");
    if (pa && state.nav.kind === "project") {
      state.projects[state.nav.id].activeAgentId = pa.dataset.switchProjAgent;
      state.selectedUid = null; tone("tick"); renderAll(); return;
    }

    const addLib = e.target.closest("[data-add-lib]");
    if (addLib) {
      const pid = addLib.dataset.addLib;
      const own = currentOwnItems();
      if (own.some((i) => i.pieceId === pid)) return;
      const uid = "u" + (++state.seq);
      own.push({ uid, pieceId: pid, enabled: true });
      state.selectedUid = uid; state.justSnappedUid = uid; state.rightView = "detail";
      tone("snap"); renderAll(); return;
    }

    const tog = e.target.closest("[data-tog]");
    if (tog) {
      const uid = tog.dataset.tog;
      if (uid.startsWith("inh:") && state.nav.kind === "agent") {
        const pid = uid.slice(4), ag = state.agentStates[state.nav.id];
        const muted = ag.mutedGlobalPieceIds.includes(pid);
        if (muted) ag.mutedGlobalPieceIds = ag.mutedGlobalPieceIds.filter((x) => x !== pid);
        else ag.mutedGlobalPieceIds.push(pid);
        tone(muted ? "snap" : "detach"); renderAll(); return;
      }
      const it = currentOwnItems().find((i) => i.uid === uid);
      if (it) { it.enabled = !it.enabled; tone(it.enabled ? "snap" : "detach"); if (it.enabled) state.justSnappedUid = it.uid; renderAll(); }
      return;
    }

    const up = e.target.closest("[data-up]");
    if (up) {
      const own = currentOwnItems(), i = own.findIndex((x) => x.uid === up.dataset.up);
      if (i > 0) { [own[i - 1], own[i]] = [own[i], own[i - 1]]; state.selectedUid = own[i - 1].uid; state.justSnappedUid = own[i - 1].uid; tone("snap"); renderAll(); }
      return;
    }
    const dn = e.target.closest("[data-dn]");
    if (dn) {
      const own = currentOwnItems(), i = own.findIndex((x) => x.uid === dn.dataset.dn);
      if (i >= 0 && i < own.length - 1) { [own[i], own[i + 1]] = [own[i + 1], own[i]]; state.selectedUid = own[i + 1].uid; state.justSnappedUid = own[i + 1].uid; tone("snap"); renderAll(); }
      return;
    }
    const del = e.target.closest("[data-del]");
    if (del) {
      const own = currentOwnItems(), i = own.findIndex((x) => x.uid === del.dataset.del);
      if (i >= 0) { own.splice(i, 1); if (state.selectedUid === del.dataset.del) state.selectedUid = null; tone("detach"); renderAll(); }
      return;
    }

    if (e.target.closest("#btn-sync-base") && state.nav.kind === "project") {
      if (live) return guarded(() => openLiveWrite(currentPhysicalKey(state)));
      const p = state.projects[state.nav.id], cfg = state.agentConfigs[p.activeAgentId];
      if (p.pendingBaseUpdate && cfg.baseFile) {
        p.baseContentByFile[cfg.baseFile] = p.pendingBaseUpdate; p.pendingBaseUpdate = null;
        state.rightView = "diff"; tone("snap"); toast("已并入原文件最新正文"); renderAll();
      }
      return;
    }

    const libRow = e.target.closest(".lib-row");
    if (libRow && !e.target.closest("button")) {
      selectPiece("lib:" + libRow.dataset.libId, "detail"); return;
    }

    const sel = e.target.closest("[data-select-uid]");
    if (sel && !e.target.closest("button")) {
      selectPiece(sel.dataset.selectUid, state.rightView === "diff" ? "detail" : state.rightView);
    }
  });

  window.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
      e.preventDefault();
      if (live) return guarded(() => live.flush());
      const b = document.getElementById("btn-write");
      if (!b.disabled) b.click(); else toast("当前拼装稿已与磁盘一致");
    }
  });

  if (document.documentElement.dataset.live === "true") {
    const version = document.documentElement.dataset.version;
    document.getElementById("app-version").textContent = "v" + version;
    document.title = `ATELIER · 提示词拼图工作台 (v${version})`;
    live = new LocalWorkspace(captureWorkspace, applyWorkspace, liveUpdate, toast);
    Object.assign(state, { pieces: {}, globalItems: [], projects: {}, agentConfigs: {}, agentStates: {},
      modelPatches: { models: {}, modelHistory: {}, patches: {}, reviews: {} },
      nav: { kind: "global", id: null }, selectedUid: null, disk: {}, fileSnaps: {}, globalSnaps: [], workspaceSnaps: [],
      seq: Date.now() * 100 + Math.floor(Math.random() * 100) });
    patchPanel = modelPatchPanel({ state, live, openModal, closeModal, post, toast, esc });
    const modelsButton = document.getElementById("btn-model-patches");
    modelsButton.hidden = false;
    modelsButton.disabled = true;
    modelsButton.onclick = () => patchPanel.open();
    document.getElementById("btn-draft-recover").onclick = () => live.restoreDraft();
    document.getElementById("btn-save-now").onclick = () => guarded(() => live.flush());
    const exit = document.getElementById("btn-exit-service");
    exit.hidden = false;
    exit.onclick = () => confirmTransaction("退出 ATELIER", "<p>保存当前草稿后停止本地服务。</p>", async () => {
      if (live.dirty) await live.flush();
      await post("/system/shutdown", {});
      live.events?.close();
      document.getElementById("draft-status").textContent = "本地服务已退出";
      closeModal();
    }, "保存并退出");
    document.getElementById("foot-guide").textContent = "多端共用 · 拖入拼装 · Ctrl+S 保存草稿";
    window.addEventListener("beforeunload", event => live.leave(event));
    live.start();
  }
  renderAll();
})();
