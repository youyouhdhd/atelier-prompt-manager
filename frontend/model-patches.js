// Model patch repository and review panel for the live workbench.
export function modelPatchPanel({ state, live, openModal, closeModal, post, toast, esc }) {
  let tab = "repository";
  let openingRevision;
  const modelText = model => model ? model.model + " · " + model.version : "设置模型（选填）";
  const verdictLabel = { supports: "补丁有效", fixed: "新版已修复", revise: "需要改写" };
  const footer = '<button type="button" class="btn" id="patch-done">关闭</button>';

  function panel(title, body, controls = footer) {
    openingRevision = live.revision;
    openModal(title, body, controls);
    const done = document.getElementById("patch-done");
    if (done) done.onclick = closeModal;
  }

  async function submit(change, button, onSuccess) {
    button.disabled = true;
    const error = document.getElementById("patch-error");
    if (error) error.textContent = "";
    try {
      const observed = openingRevision;
      if (observed !== live.revision) throw new Error("工作区已更新，请重新打开模型补丁面板。");
      await live.flush();
      const requestRevision = live.revision;
      const result = await post("/model-patches/change", { baseRevision: requestRevision, change });
      if (!live.dirty && live.revision <= result.revision) live.applyBootstrap(result);
      toast("模型补丁设置已保存，请审阅待同步差异");
      onSuccess?.();
    } catch (failure) {
      if (failure.code === "WORKSPACE_STALE") await live.refresh().catch(() => {});
      if (error?.isConnected) error.textContent = failure.message;
      else toast(failure.message);
    } finally {
      button.disabled = false;
    }
  }

  function tabBar() {
    const names = { repository: "补丁仓库", models: "Agent 模型", reviews: "版本复核" };
    const count = Object.values(state.modelPatches.reviews).filter(review => review.pending).length;
    return '<div class="modal-tabs patch-tabs">' + Object.entries(names).map(([id, name]) =>
      `<button type="button" class="modal-tab ${id === tab ? "active" : ""}" aria-pressed="${id === tab}" data-patch-tab="${id}">${name}${id === "reviews" && count ? `（${count}）` : ""}</button>`).join("") + "</div>";
  }

  const notice = '<p id="patch-error" class="transaction-error" role="alert"></p>';

  function open(next = "repository") {
    if (!live.ready || live.recovery) return;
    tab = next;
    let body;
    if (tab === "models") {
      body = '<p class="patch-help">Codex CLI 和 Claude Code CLI 是读取规则的程序。此处登记程序实际使用的模型及模型版本，用于匹配补丁。换版后请审阅并同步受影响的规则文件。</p>' +
        Object.values(state.agentConfigs).filter(cfg => cfg.enabled).map(cfg => `
          <div class="ledger-row"><div><strong>${esc(cfg.name)}</strong><small>${esc(modelText(state.modelPatches.models[cfg.id]))}</small></div>
          <button type="button" class="btn btn-xs" data-patch-model="${esc(cfg.id)}">登记或换版</button></div>`).join("");
    } else if (tab === "reviews") {
      const list = Object.entries(state.modelPatches.reviews).sort((a, b) => Number(b[1].pending) - Number(a[1].pending) || b[0].localeCompare(a[0]));
      body = '<p class="patch-help">待复核时，新版本暂停使用该补丁。旧版适用条件继续保留。</p>' +
        (list.map(([id, review]) => `
          <div class="ledger-row"><div><strong>${esc(state.pieces[review.pieceId].title)}</strong>
          <small>${esc(state.agentConfigs[review.target.agent]?.name || review.target.agent)} · ${esc(modelText(review.target))} ·
          ${review.pending ? "待复核" : verdictLabel[review.history.at(-1)?.verdict]}</small></div>
          <button type="button" class="btn btn-xs" data-patch-review="${esc(id)}">${review.pending ? "复核" : "查看记录"}</button></div>`).join("") || "<p>当前没有复核记录。</p>");
    } else {
      const rows = Object.entries(state.modelPatches.patches).map(([id, patch]) => {
        const title = state.pieces[id].title;
        return `<div class="patch-row ledger-row"><div><strong>${esc(title)}</strong>
          <small>${patch.retired ? "已下线" : patch.enabled ? "已开启" : "已关闭"} · ${patch.targets.length} 条匹配条件</small>
          <small class="patch-targets">${patch.targets.map(t => esc((state.agentConfigs[t.agent]?.name || t.agent) + " / " + modelText(t))).join("、")}</small></div>
          <div class="patch-row-actions"><button type="button" class="btn btn-xs" data-patch-configure="${esc(id)}">编辑匹配</button>
          ${patch.retired ? "" : `<button type="button" role="switch" aria-checked="${patch.enabled}" aria-label="${esc(title)}" class="btn btn-xs" data-patch-toggle="${esc(id)}">${patch.enabled ? "关闭" : "开启"}</button>`}
          <button type="button" class="btn btn-xs" data-patch-retire="${esc(id)}">${patch.retired ? "恢复" : "下线"}</button></div></div>`;
      }).join("");
      body = '<div class="patch-toolbar"><p class="patch-help">补丁通过现有拼图引用进入全局、Agent 或项目板。Agent、模型和版本须全部匹配。</p>' +
        '<button type="button" id="patch-create" class="btn btn-stamp btn-xs">新建补丁</button></div>' +
        (rows || "<p>补丁仓库为空。</p>");
    }

    panel("模型版本补丁", tabBar() + body + notice);
    const main = document.getElementById("modal-main");
    main.querySelectorAll("[data-patch-tab]").forEach(button => button.onclick = () => open(button.dataset.patchTab));
    main.querySelectorAll("[data-patch-model]").forEach(button => button.onclick = () => editModel(button.dataset.patchModel));
    main.querySelectorAll("[data-patch-review]").forEach(button => button.onclick = () => review(button.dataset.patchReview));
    main.querySelectorAll("[data-patch-configure]").forEach(button => button.onclick = () => editPatch(button.dataset.patchConfigure));
    main.querySelectorAll("[data-patch-toggle]").forEach(button => button.onclick = () => {
      const pieceId = button.dataset.patchToggle;
      submit({ kind: "set-enabled", pieceId, enabled: !state.modelPatches.patches[pieceId].enabled }, button, () => open("repository"));
    });
    main.querySelectorAll("[data-patch-retire]").forEach(button => button.onclick = () => {
      const pieceId = button.dataset.patchRetire;
      const patch = state.modelPatches.patches[pieceId];
      submit({ kind: "set-retired", pieceId, retired: !patch.retired }, button, () => open("repository"));
    });
    const add = document.getElementById("patch-create");
    if (add) add.onclick = () => editPatch();
  }

  function form(title, html, label, handler, back) {
    panel(title, html + notice,
      `<button type="button" class="btn" id="patch-back">返回</button><button type="button" class="btn btn-stamp" id="patch-submit">${label}</button>`);
    document.getElementById("patch-submit").onclick = event => {
      try { submit(handler(), event.currentTarget, back); }
      catch (failure) { document.getElementById("patch-error").textContent = failure.message; }
    };
    document.getElementById("patch-back").onclick = back;
  }

  function editModel(agent) {
    const current = state.modelPatches.models[agent];
    form(`登记 ${state.agentConfigs[agent].name} 模型`, `
      <p class="patch-help">仅在使用模型专用补丁时填写。普通拼图可直接使用。填写客户端实际选用的模型标识和版本，两项须与补丁的匹配值一致。</p>
      <div class="two-col">
        <label class="field-group">模型标识<input id="patch-model-id" maxlength="160" value="${esc(current?.model || "")}"></label>
        <label class="field-group">模型版本<input id="patch-model-version" maxlength="160" value="${esc(current?.version || "")}"></label>
      </div>`, "保存模型版本", () => ({ kind: "set-model", agent,
        model: document.getElementById("patch-model-id").value, version: document.getElementById("patch-model-version").value,
      }), () => open("models"));
  }

  function editPatch(pieceId) {
    const existing = state.modelPatches.patches[pieceId];
    const nav = state.nav;
    const agent = nav.kind === "agent" ? nav.id : nav.kind === "project" ? state.projects[nav.id]?.activeAgentId : "";
    const model = state.modelPatches.models[agent];
    const draftTargets = existing?.targets || [{ agent, model: model?.model || "", version: model?.version || "" }];
    const scopeText = nav.kind === "agent" ? state.agentConfigs[nav.id]?.name :
      nav.kind === "project" ? state.projects[nav.id]?.name : "全局板";
    form(pieceId ? `设置 ${state.pieces[pieceId].title} 的模型匹配` : "新建模型补丁",
      `${pieceId ? "" : `<label class="field-group">补丁标题<input id="patch-title"></label>
      <label class="field-group">补丁正文<textarea id="patch-body" rows="4"></textarea></label>
      <label class="field-group">使用位置<select id="patch-placement"><option value="board">加入${esc(scopeText)}</option>
      <option value="library">仅存入拼图库</option></select></label>`}
      <div id="patch-matches" class="patch-matches"></div><button type="button" class="btn btn-xs" id="patch-add-match">增加匹配条件</button>`,
      "保存补丁", () => {
        const targets = [...document.querySelectorAll(".patch-match")].map(row => {
          const [agent, model, version] = [...row.querySelectorAll("input, select")].map(input => input.value);
          return { agent, model, version };
        });
        if (!targets.length || targets.some(t => !t.agent || !t.model.trim() || !t.version.trim())) throw new Error("请填全每行的 Agent、模型和版本。");
        if (pieceId) return { kind: "configure", pieceId, targets };
        const board = document.getElementById("patch-placement").value === "board" ?
          (nav.kind === "global" ? { kind: "global" } : { kind: nav.kind, id: nav.id }) : null;
        const title = document.getElementById("patch-title").value;
        const body = document.getElementById("patch-body").value;
        if (!title.trim() || !body.trim()) throw new Error("请填写补丁标题和正文。");
        return { kind: "create", title, body, targets, board };
      }, () => open("repository"));

    function addMatch(target) {
      const row = document.createElement("div");
      row.className = "patch-match";
      row.innerHTML = `
        <label class="field-group">Agent<select><option value="">请选择</option>${Object.values(state.agentConfigs).map(cfg =>
          `<option value="${esc(cfg.id)}" ${cfg.id === target.agent ? "selected" : ""}>${esc(cfg.name)}</option>`).join("")}</select></label>
        <label class="field-group">模型<input maxlength="160" value="${esc(target.model)}"></label>
        <label class="field-group">版本<input maxlength="160" value="${esc(target.version)}"></label>
        <button type="button" class="btn btn-xs" aria-label="移除此匹配条件">移除</button>`;
      row.querySelector("button").onclick = () => row.remove();
      row.querySelector("select").onchange = event => {
        const bound = state.modelPatches.models[event.target.value];
        const [model, version] = row.querySelectorAll("input");
        if (!model.value && !version.value && bound) {
          model.value = bound.model;
          version.value = bound.version;
        }
      };
      document.getElementById("patch-matches").append(row);
    }
    draftTargets.forEach(addMatch);
    document.getElementById("patch-add-match").onclick = () => addMatch({ agent: "", model: "", version: "" });
  }

  function review(id) {
    const entry = state.modelPatches.reviews[id];
    const title = state.pieces[entry.pieceId].title;
    const summary = `<p class="patch-help">${esc(state.agentConfigs[entry.target.agent]?.name || entry.target.agent)} ·
      ${esc(modelText(entry.previous))} → ${esc(modelText(entry.target))}</p>`;
    const history = entry.history.map(row => `<div class="ledger-row patch-history"><div><strong>${verdictLabel[row.verdict]}</strong>
      <small>${esc(new Date(row.atMs).toLocaleString("zh-CN"))}</small><p>${esc(row.note)}</p></div></div>`).join("");
    if (entry.pending) {
      form(`复核 ${title}`, summary + history + `
        <label class="field-group">复核结论<select id="patch-verdict">
          <option value="fixed">新版已修复 · 继续跳过</option>
          <option value="supports">补丁仍有效 · 启用此版本</option>
          <option value="revise">需要改写 · 继续跳过</option>
        </select></label>
        <label class="field-group">观察记录<textarea id="patch-review-note" rows="4" placeholder="记下复现任务或验证结果"></textarea></label>`,
        "保存复核结论", () => {
          const note = document.getElementById("patch-review-note").value;
          if (!note.trim()) throw new Error("请填写复核观察。");
          return { kind: "review", reviewId: id, verdict: document.getElementById("patch-verdict").value, note };
        }, () => open("reviews"));
    } else {
      panel(`复核记录 · ${title}`, summary + history + notice,
        '<button class="btn" type="button" id="patch-review-back">返回</button><button class="btn btn-outline" type="button" id="patch-reopen">重新复核</button>');
      document.getElementById("patch-review-back").onclick = () => open("reviews");
      document.getElementById("patch-reopen").onclick = event => submit({ kind: "reopen", reviewId: id }, event.currentTarget, () => open("reviews"));
    }
  }

  return { open, editPatch, editModel, modelText };
}

