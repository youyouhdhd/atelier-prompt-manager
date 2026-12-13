const piecePaths = new Map();

export function buildJigsawPath(hasTopSocket, hasBottomTab, yOffset = 0, bodyHeight = 104) {
  const key = [hasTopSocket, hasBottomTab, yOffset].join();
  const cached = bodyHeight === 104 && piecePaths.get(key);
  if (cached) return cached;
  const y0 = yOffset;
  const y1 = bodyHeight + yOffset;
  const r = 10;
  let d = `M ${r} ${y0}`;

  // 顶边（左 → 右）
  if (hasTopSocket) {
    d += ` L 166 ${y0}`;
    d += ` C 178 ${y0}, 186 ${y0 + 3}, 182 ${y0 + 9}`;
    d += ` C 176 ${y0 + 16}, 184 ${y0 + 22}, 200 ${y0 + 22}`;
    d += ` C 216 ${y0 + 22}, 224 ${y0 + 16}, 218 ${y0 + 9}`;
    d += ` C 214 ${y0 + 3}, 222 ${y0}, 234 ${y0}`;
  }
  d += ` L ${400 - r} ${y0} Q 400 ${y0} 400 ${y0 + r}`;
  d += ` L 400 ${y1 - r} Q 400 ${y1} ${400 - r} ${y1}`;

  // 底边（右 → 左，与顶凹槽精确镜像互补）
  if (hasBottomTab) {
    d += ` L 234 ${y1}`;
    d += ` C 222 ${y1}, 214 ${y1 + 3}, 218 ${y1 + 9}`;
    d += ` C 224 ${y1 + 16}, 216 ${y1 + 22}, 200 ${y1 + 22}`;
    d += ` C 184 ${y1 + 22}, 176 ${y1 + 16}, 182 ${y1 + 9}`;
    d += ` C 186 ${y1 + 3}, 178 ${y1}, 166 ${y1}`;
  }
  d += ` L ${r} ${y1} Q 0 ${y1} 0 ${y1 - r}`;
  d += ` L 0 ${y0 + r} Q 0 ${y0} ${r} ${y0} Z`;
  if (bodyHeight === 104) piecePaths.set(key, d);
  return d;
}

function updateOutline(piece, bodyHeight) {
  const hasTop = piece.dataset.top === "1";
  const hasBottom = piece.dataset.bottom === "1";
  const svg = piece.querySelector(".piece-svg");
  const face = buildJigsawPath(hasTop, hasBottom, 0, bodyHeight);
  svg.setAttribute("viewBox", `0 0 400 ${bodyHeight + 28}`);
  for (const path of svg.querySelectorAll("[data-role]")) {
    path.setAttribute("d", path.dataset.role === "edge" ? buildJigsawPath(hasTop, hasBottom, 4, bodyHeight) : face);
  }
}

const outlines = new ResizeObserver(entries => {
  for (const entry of entries) {
    const piece = entry.target.parentElement;
    if (!piece?.isConnected) continue;
    const height = Math.ceil(entry.borderBoxSize[0].blockSize);
    piece.dataset.bodyHeight = height;
    updateOutline(piece, height);
  }
});

export function watchJigsawOutlines(board) {
  outlines.disconnect();
  for (const content of board.querySelectorAll(".piece-content")) outlines.observe(content, { box: "border-box" });
}

export function installJigsawDrag({
  getState, currentOwnItems, layerStyles, pad2, esc, fmtBytes, byteLen,
  summarize, tone, toast, renderAll,
}) {
  /* ==================== 9. 对称物理拖拽（原位隐藏 + 真凹凸零缝占位槽 + 零抖动排序 + 防穿透误触） ==================== */
  let pendingDrag = null;
  let drag = null;
  let suppressClickUntil = 0;
  let dragFrame;
  const wrapShapes = new WeakMap();

  // 捕获阶段拦截拖拽松手后紧随其后的浏览器 click 穿透，杜绝误触静音拨片或按钮
  window.addEventListener("click", (e) => {
    if (Date.now() < suppressClickUntil) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);

  function updateWrapJigsawShape(wrapEl, hasTop, hasBottom) {
    const shape = (hasTop ? 1 : 0) | (hasBottom ? 2 : 0);
    if (wrapShapes.get(wrapEl) === shape) return;
    wrapShapes.set(wrapEl, shape);
    const piece = wrapEl.querySelector(".jigsaw-piece");
    if (!piece) return;
    piece.classList.toggle("flat-top", !hasTop);
    piece.dataset.top = hasTop ? "1" : "0";
    piece.dataset.bottom = hasBottom ? "1" : "0";
    updateOutline(piece, Number(piece.dataset.bodyHeight) || 104);
  }

  function updateSlotShape(slotEl, hasTop, hasBottom, labelText) {
    const p = buildJigsawPath(hasTop, hasBottom, 0);
    const pathEl = slotEl.querySelector("path");
    if (pathEl) pathEl.setAttribute("d", p);
    slotEl.classList.toggle("flat-top", !hasTop);
    const lb = slotEl.querySelector(".jigsaw-slot-label");
    if (lb) lb.textContent = labelText;
  }

  function createJigsawSlot() {
    const el = document.createElement("div");
    el.className = "jigsaw-slot-wrap";
    el.innerHTML = `
      <svg viewBox="0 0 400 132" preserveAspectRatio="none" aria-hidden="true">
        <path d="" fill="var(--vermilion-soft)" stroke="var(--vermilion)" stroke-width="2" stroke-dasharray="6 4" stroke-linejoin="round" />
      </svg>
      <div class="jigsaw-slot-label"></div>
    `;
    return el;
  }

  // 实时把前缀块 + 可见剩余块 + 凹凸虚线占位槽同步成一条 0.0px 严丝合缝的完整拼图链
  function syncDragVisualChain(slotEl, slotIdx) {
    const { list, prefixes, remaining } = drag;
    if (!list) return;

    if (slotEl && slotIdx >= 0) {
      if (slotIdx >= remaining.length) list.appendChild(slotEl);
      else list.insertBefore(slotEl, remaining[slotIdx]);
    } else if (slotEl && slotEl.parentNode) {
      slotEl.remove();
    }

    const sortableVisual = [];
    for (let i = 0; i <= remaining.length; i++) {
      if (slotEl && slotIdx === i) sortableVisual.push(slotEl);
      if (i < remaining.length) sortableVisual.push(remaining[i]);
    }
    const allVisual = [...prefixes, ...sortableVisual];
    const total = allVisual.length;

    allVisual.forEach((node, pos) => {
      const isSlot = node === slotEl;
      const hasTop = pos > 0;
      const hasBottom = pos < total - 1;
      node.style.zIndex = String(Math.max(1, 30 - pos));
      node.classList.toggle("interlocked", hasTop);

      if (isSlot) {
        const displayPos = prefixes.length + slotIdx + 1;
        updateSlotShape(node, hasTop, hasBottom, `松手嵌合至此 · 第 ${pad2(displayPos)} 块`);
      } else {
        updateWrapJigsawShape(node, hasTop, hasBottom);
      }
    });
  }

  function beginFloat(x, y, opts) {
    const sty = layerStyles[opts.layer] || layerStyles.global;
    const ghost = document.createElement("div");
    ghost.className = "drag-floating";
    const topP = buildJigsawPath(true, true, 0);
    const edgeP = buildJigsawPath(true, true, 4);
    ghost.innerHTML = `
      <svg viewBox="0 0 400 132" preserveAspectRatio="none" style="position:absolute;inset:0;width:100%;height:100%;overflow:visible;">
        <path class="g-edge" d="${edgeP}" fill="${sty.edge}" />
        <path class="g-face" d="${topP}" fill="${sty.face}" stroke="rgba(255,255,255,0.35)" stroke-width="1.5" />
      </svg>
      <div style="position:relative;z-index:2;padding:24px 18px 0;color:#faf8f4;">
        <div style="display:flex;justify-content:space-between;align-items:baseline;gap:8px;">
          <strong style="font-size:13.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(opts.title)}</strong>
          <span class="ghost-tag" style="font-family:var(--font-mono);font-size:10.5px;opacity:0.85;flex:none;">${fmtBytes(byteLen(opts.body))}</span>
        </div>
        <div style="font-size:11.5px;opacity:0.84;margin-top:4px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${esc(summarize(opts.body))}</div>
      </div>
    `;
    document.body.appendChild(ghost);
    document.body.classList.add("dragging");

    let sourceEl = null;
    let initialIdx = -1;
    const list = document.getElementById("puzzle-sortable");
    const board = document.getElementById("jigsaw-board");
    const allItems = [...(list?.children || [])].filter(el => el.classList.contains("jigsaw-item-wrap"));
    const zone = document.getElementById("detach-zone");
    if (opts.src === "board") {
      zone.classList.add("visible");
      initialIdx = allItems.findIndex((el) => el.dataset.uid === opts.uid);
      sourceEl = initialIdx >= 0 ? allItems[initialIdx] : null;
      sourceEl?.classList.add("is-drag-source");
    }

    const slotEl = createJigsawSlot();
    drag = {
      ...opts, ghost, sty, sourceEl, slotEl, list, zone,
      column: document.querySelector(".col-puzzle"),
      prefixes: [...board.children].filter(el => el.classList.contains("jigsaw-item-wrap")),
      remaining: allItems.filter(el => el !== sourceEl),
      face: ghost.querySelector(".g-face"), edge: ghost.querySelector(".g-edge"), tag: ghost.querySelector(".ghost-tag"),
      idx: initialIdx, lastIdx: initialIdx, willRemove: false, size: fmtBytes(byteLen(opts.body)),
    };
    if (initialIdx >= 0) syncDragVisualChain(slotEl, initialIdx);
    moveFloat(x, y);
    tone("tick");
  }

  function moveFloat(x, y) {
    drag.ghost.style.translate = `${x - 160}px ${y - 44}px`;
    const boardRect = drag.column.getBoundingClientRect();
    const insideBoard = x >= boardRect.left - 18 && x <= boardRect.right + 18 && y >= boardRect.top && y <= boardRect.bottom;
    const willRemove = drag.src === "board" && !insideBoard;
    if (drag.willRemove !== willRemove) {
      drag.willRemove = willRemove;
      drag.ghost.classList.toggle("will-remove", willRemove);
      drag.face.setAttribute("fill", willRemove ? "var(--danger)" : drag.sty.face);
      drag.edge.setAttribute("fill", willRemove ? "#7a1d17" : drag.sty.edge);
      drag.tag.textContent = willRemove ? "松手拆下移除" : drag.size;
      drag.zone.classList.toggle("hot", willRemove);
      if (willRemove) tone("detach");
    }

    if (!insideBoard) {
      if (drag.idx !== -1) {
        drag.idx = -1;
        drag.lastIdx = -1;
        syncDragVisualChain(drag.slotEl, -1);
      }
      return;
    }

    if (!drag.list) return;
    const remaining = drag.remaining;

    // Compare the pointer with the visible body of each card.
    const midpoint = card => {
      const rect = card.getBoundingClientRect();
      return rect.top + (rect.height - 28) / 2;
    };
    let idx = drag.idx;
    if (idx < 0 || idx > remaining.length) {
      idx = remaining.length;
      for (let i = 0; i < remaining.length; i++) {
        if (y < midpoint(remaining[i])) { idx = i; break; }
      }
    } else {
      while (idx > 0) {
        if (y < midpoint(remaining[idx - 1])) idx--;
        else break;
      }
      while (idx < remaining.length) {
        if (y > midpoint(remaining[idx])) idx++;
        else break;
      }
    }

    if (idx !== drag.idx || !drag.slotEl.parentNode) {
      drag.idx = idx;
      if (idx !== drag.lastIdx) { drag.lastIdx = idx; tone("tick"); }
      syncDragVisualChain(drag.slotEl, idx);
    }
  }

  function finishFloat() {
    const state = getState();
    if (!drag) return;
    const d = drag; drag = null;
    suppressClickUntil = Date.now() + 280;
    d.ghost.remove();
    if (d.slotEl && d.slotEl.parentNode) d.slotEl.remove();
    if (d.sourceEl) d.sourceEl.classList.remove("is-drag-source");
    document.body.classList.remove("dragging");
    document.getElementById("detach-zone").classList.remove("visible", "hot");

    const own = currentOwnItems();
    if (d.src === "board" && d.willRemove) {
      const idx = own.findIndex((i) => i.uid === d.uid);
      if (idx >= 0) {
        own.splice(idx, 1);
        if (state.selectedUid === d.uid) state.selectedUid = null;
        tone("detach");
        toast(`已将「${d.title}」拖出拆下（原件保留在提示词拼图库）`);
        renderAll();
      }
      return;
    }
    if (d.idx < 0) { renderAll(); return; }

    if (d.src === "lib") {
      if (own.some((i) => i.pieceId === d.pieceId)) { toast("该提示词拼图已在当前拼图板中"); renderAll(); return; }
      const uid = "u" + (++state.seq);
      own.splice(d.idx, 0, { uid, pieceId: d.pieceId, enabled: true });
      state.selectedUid = uid; state.justSnappedUid = uid;
      tone("snap"); renderAll();
    } else if (d.src === "board") {
      const from = own.findIndex((i) => i.uid === d.uid);
      if (from < 0) { renderAll(); return; }
      // d.idx 是基于“已隐藏源块后的剩余列表”算出的精确落位，直接拔出再插入 d.idx 即可！
      const [mv] = own.splice(from, 1);
      const to = Math.max(0, Math.min(d.idx, own.length));
      own.splice(to, 0, mv);
      state.selectedUid = mv.uid;
      if (from !== to) { state.justSnappedUid = mv.uid; tone("snap"); }
      renderAll();
    }
  }

  document.addEventListener("pointerdown", (e) => {
    suppressClickUntil = 0;
    const state = getState();
    if (e.button !== 0 || e.target.closest("button, input, textarea, select")) return;
    const bd = e.target.closest("[data-drag]");
    if (bd) {
      const uid = bd.dataset.drag;
      const it = currentOwnItems().find((i) => i.uid === uid);
      if (!it) return;
      const p = it.priv || state.pieces[it.pieceId];
      const layer = it.priv ? (state.nav.kind === "agent" ? "agent" : "project") : p.layer;
      pendingDrag = { sx: e.clientX, sy: e.clientY, opts: { src: "board", uid, title: p.title, body: p.body, layer } };
      return;
    }
    const lr = e.target.closest(".lib-row");
    if (lr) {
      const pid = lr.dataset.libId;
      const p = state.pieces[pid]; if (!p) return;
      pendingDrag = { sx: e.clientX, sy: e.clientY, opts: { src: "lib", pieceId: pid, title: p.title, body: p.body, layer: p.layer } };
    }
  });
  window.addEventListener("pointermove", (e) => {
    if (pendingDrag && !drag) {
      if (Math.hypot(e.clientX - pendingDrag.sx, e.clientY - pendingDrag.sy) >= 5) {
        const o = pendingDrag.opts; pendingDrag = null; beginFloat(e.clientX, e.clientY, o);
      }
      return;
    }
    if (drag) {
      drag.pointer = [e.clientX, e.clientY];
      if (!dragFrame) dragFrame = requestAnimationFrame(() => {
        dragFrame = 0;
        if (drag?.pointer) moveFloat(...drag.pointer);
      });
    }
  });
  const finishPointer = (event) => {
    pendingDrag = null;
    if (dragFrame) {
      cancelAnimationFrame(dragFrame);
      dragFrame = 0;
    }
    if (drag && event.type === "pointerup") moveFloat(event.clientX, event.clientY);
    if (drag && event.type === "pointercancel") {
      drag.willRemove = false;
      drag.idx = -1;
    }
    finishFloat();
  };
  window.addEventListener("pointerup", finishPointer);
  window.addEventListener("pointercancel", finishPointer);
}
