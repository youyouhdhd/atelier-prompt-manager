// Authoritative workspace and transaction transport for the embedded workbench.
export async function request(path, method = "GET", body, options = {}) {
  const response = await fetch("/api" + path, {
    method, cache: "no-store", ...options,
    ...(body === undefined ? {} : {
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    }),
  });
  const value = await response.json().catch(() => ({}));
  if (!response.ok) {
    const failure = new Error(value.error?.message || `本地服务返回 ${response.status}`);
    Object.assign(failure, value.error, { status: response.status });
    throw failure;
  }
  return value;
}

const STORAGE_KEY = ["atelier", "draft", "v1"].join(".");

export class LocalWorkspace {
  constructor(capture, apply, update, report) {
    this.capture = capture;
    this.apply = apply;
    this.update = update;
    this.report = report;
    this.contexts = {};
    this.contextRequests = new Map();
    this.targets = {};
    this.revision = null;
    this.ready = false;
    this.saved = "";
    this.pendingEdit = false;
    this.editSequence = 0;
    this.savedAt = null;
    this.saveFailed = false;
    this.generation = 0;
    this.queue = Promise.resolve();
    this.status = "正在连接";
  }

  encode(draft) {
    return JSON.stringify({ ...draft, revision: 0 });
  }

  get dirty() {
    return this.pendingEdit;
  }

  confirmSave() {
    this.savedAt = new Date();
    this.update("status");
  }

  applyBootstrap(data, { confirmed = false } = {}) {
    clearTimeout(this.timer);
    this.pendingEdit = false;
    this.saveFailed = false;
    this.ready = true;
    this.recovery = data.recoveryRequired;
    this.revision = data.revision;
    this.targets = Object.fromEntries((data.targets || []).flatMap(t => [t.owner, ...t.readers].map(key => [key, t])));
    this.counts = data.snapshotCounts || {};
    this.contexts = {};
    this.generation++;
    if (data.workspace) {
      this.apply(data.workspace);
      this.saved = this.encode(this.capture());
    }
    if (confirmed) this.savedAt = new Date();
    this.status = this.recovery ? "工作区待恢复" : "草稿已保存";
    this.update();
  }

  async start() {
    try {
      const data = await request("/bootstrap");
      this.applyBootstrap(data);
      this.connect(data.latestEventId);
    } catch (error) {
      this.status = error.status === 401 ? "请用本地启动链接打开" : "本地服务连接失败";
      this.update();
    }
  }

  connect(cursor) {
    this.events?.close();
    const connection = new EventSource("/api/events?since=" + encodeURIComponent(cursor));
    this.events = connection;
    connection.onopen = () => { this.online = true; };
    connection.onerror = () => { this.online = false; };
    for (const type of ["external_change", "base_updated", "workspace_changed", "resync_required"]) {
      connection.addEventListener(type, event => {
        const data = JSON.parse(event.data);
        this.lastEvent = event.lastEventId;
        this.generation++;
        if (data.targetId) {
          for (const [key, target] of Object.entries(this.targets)) {
            if (target.targetId === data.targetId) delete this.contexts[key];
          }
        } else {
          this.contexts = {};
        }
        if (type === "resync_required" || data.revision !== this.revision) {
          this.refresh().catch(error => this.report(error.message));
        } else this.update(data.targetId ? "context" : "saved");
      });
    }
  }

  readSaved() {
    try { return JSON.parse(sessionStorage.getItem(STORAGE_KEY)); }
    catch { return null; }
  }

  get hasBackup() {
    try { return Boolean(sessionStorage.getItem(STORAGE_KEY)); }
    catch { return false; }
  }

  stash(draft = this.capture()) {
    try { sessionStorage.setItem(STORAGE_KEY, JSON.stringify({ revision: this.revision, saved: JSON.parse(this.saved), draft })); }
    catch { /* A storage quota must not stop a workspace save. */ }
  }

  restoreDraft() {
    const backup = this.readSaved();
    if (!backup?.draft || !backup?.saved || !this.ready || this.recovery) return;
    const current = this.capture();
    const merged = structuredClone(current);
    const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    // Apply only the user's changed records to the server copy. Keep registered paths from the server.
    for (const field of ["pieces", "agentStates", "projects", "agentConfigs"]) {
      const before = backup.saved[field] || {};
      const draft = backup.draft[field] || {};
      for (const id of new Set([...Object.keys(before), ...Object.keys(draft)])) {
        if (same(before[id], draft[id])) continue;
        if (field === "projects") {
          if (draft[id] && current.projects[id]) {
            const { dir, enabledAgents, ...editable } = draft[id];
            const restored = { ...current.projects[id], ...editable };
            if (!enabledAgents.includes(restored.activeAgentId) ||
                !restored.enabledAgents.includes(restored.activeAgentId)) restored.activeAgentId = current.projects[id].activeAgentId;
            restored.frontmatterByAgent = Object.fromEntries(Object.entries(restored.frontmatterByAgent)
              .filter(([agent]) => restored.enabledAgents.includes(agent)));
            merged.projects[id] = restored;
          }
        } else if (field === "agentConfigs") {
          if (draft[id] && current.agentConfigs[id]) {
            for (const key of ["name", "enabled", "eol", "limitBytes", "defaultFrontmatter"]) {
              if (!same(before[id]?.[key], draft[id][key])) merged.agentConfigs[id][key] = draft[id][key];
            }
          }
        } else if (draft[id] !== undefined) merged[field][id] = draft[id];
        else delete merged[field][id];
      }
    }
    for (const field of ["globalItems", "uiPrefs"]) {
      if (!same(backup.saved[field], backup.draft[field])) merged[field] = backup.draft[field];
    }
    this.apply(merged);
    this.changed();
    this.update();
  }

  changed(knownEdit = false, composing = false) {
    if (!this.ready || this.recovery || this.revision === null) return;
    if (!knownEdit && !this.dirty && this.encode(this.capture()) === this.saved) return;
    const announce = !this.pendingEdit || this.saveFailed;
    this.pendingEdit = true;
    this.editSequence++;
    this.saveFailed = false;
    if (this.status !== "正在保存草稿") this.status = "草稿待保存";
    clearTimeout(this.timer);
    if (!composing) {
      this.timer = setTimeout(() => this.flush().catch(error => this.report(error.message)), knownEdit ? 700 : 250);
    }
    if (announce) this.update("status");
  }

  flush() {
    clearTimeout(this.timer);
    const task = this.queue.catch(() => {}).then(() => this.save());
    this.queue = task;
    return task;
  }

  async save() {
    if (!this.ready || this.recovery) throw new Error("工作区尚不可写");
    const hadEdits = this.dirty;
    while (this.dirty) {
      const sequence = this.editSequence;
      const draft = this.capture();
      const encoded = this.encode(draft);
      if (encoded === this.saved) {
        this.pendingEdit = false;
        break;
      }
      const payload = { baseRevision: this.revision, workspace: draft };
      this.stash(draft);
      this.status = "正在保存草稿";
      this.saveFailed = false;
      this.update("status");
      try {
        const { revision } = await request("/workspace", "PUT", payload);
        this.revision = revision;
        this.saved = encoded;
        this.savedAt = new Date();
        this.pendingEdit = this.editSequence !== sequence;
        this.contexts = {};
        this.generation++;
      } catch (error) {
        this.stash();
        this.status = "保存失败 · 可重试";
        this.saveFailed = true;
        if (error.code === "WORKSPACE_STALE") {
          await this.refresh({ discardLocal: true });
          this.status = "已载入较新版本，可恢复本页草稿";
        }
        this.update();
        throw error;
      }
    }
    if (hadEdits) {
      try { sessionStorage.removeItem(STORAGE_KEY); } catch { /* Storage can be disabled. */ }
    }
    this.status = "草稿已保存";
    if (hadEdits) this.update("saved");
    else this.update("status");
  }

  async refresh({ discardLocal = false } = {}) {
    if (this.dirty && !discardLocal) {
      this.update();
      return;
    }
    const revision = this.revision;
    const data = await request("/bootstrap");
    if (!discardLocal && (this.dirty || revision !== this.revision)) return;
    if (discardLocal && this.dirty) this.stash();
    this.applyBootstrap(data);
  }

  async context(key) {
    if (!key || !this.ready || this.recovery || this.dirty) return null;
    const revision = this.revision;
    const generation = this.generation;
    const existing = this.contexts[key];
    if (existing) return existing;
    const id = key + "/" + generation;
    if (!this.contextRequests.has(id)) {
      const loading = request("/files/context?key=" + encodeURIComponent(key)).then(data => {
        if (data.revision !== revision || this.revision !== revision || this.generation !== generation || this.dirty) return null;
        this.contexts[key] = data;
        return data;
      }).finally(() => this.contextRequests.delete(id));
      this.contextRequests.set(id, loading);
    }
    return this.contextRequests.get(id);
  }

  leave(event) {
    if (!this.dirty) return;
    this.stash();
    const body = { baseRevision: this.revision, workspace: this.capture() };
    if (JSON.stringify(body).length < 48_000) {
      request("/workspace", "PUT", body, { keepalive: true }).catch(() => {});
    }
    event.preventDefault();
    event.returnValue = "";
  }
}

export const post = (path, body = {}) => request(path, "POST", body);
export function operationId() {
  return crypto.randomUUID();
}

