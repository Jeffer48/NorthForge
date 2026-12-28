"use strict";

const invoke = (...a) => window.__TAURI__.core.invoke(...a);

const $ = (id) => document.getElementById(id);
const statusEl = $("status");

let lastMods = [];
let lastOverview = null;
let searchTerm = "";
let selectedModIds = new Set();
let selAnchor = null;

function setStatus(msg, kind = "") {
  statusEl.textContent = msg;
  statusEl.className = kind; // "", "ok", "warn", "err"
}

async function call(cmd, args, okMsg) {
  try {
    const r = await invoke(cmd, args);
    if (okMsg) setStatus(okMsg, "ok");
    return r;
  } catch (e) {
    setStatus(`${cmd}: ${e} (detalle en Ajustes → Registros)`, "err");
    throw e;
  }
}

/** Ejecuta una mutación y re-sincroniza plugins.txt en best-effort. */
async function mutate(label, fn) {
  const wasMounted = !!lastOverview?.mounted;
  try {
    await fn();
  } catch {
    await refresh(false);
    return; // call() ya mostró el error
  }
  await refresh(false);
  const autoNote = wasMounted && !lastOverview?.mounted ? " (overlay desmontado automáticamente)" : "";
  try {
    const r = await invoke("sync_plugins_cmd");
    setStatus(`${label}${autoNote}. ✓ ${r.count} plugins sincronizados.`, "ok");
  } catch (e) {
    setStatus(`${label}${autoNote}. ⚠ plugins.txt no sincronizado: ${e}`, "warn");
  }
  await refresh(false);
}

// ---------- render ----------

function pill(ok, t) {
  return `<span class="pill ${ok ? "ok" : "no"}">${t}</span>`;
}

function shortPath(p, keep = 42) {
  if (p.length <= keep) return p;
  const cut = Math.floor((keep - 3) / 2);
  return p.slice(0, cut) + "…" + p.slice(p.length - (keep - 3 - cut));
}

function renderChip(id, label, dir, source, kind, gameId) {
  const el = $(id);
  const found = !!dir;
  const srcTag = source === "manual" ? `<span class="src">manual</span>`
    : source === "auto" ? `<span class="src">auto</span>`
    : source === "manual-missing" ? `<span class="src">manual (rota)</span>` : "";
  el.innerHTML = `<span class="chip-txt">
      <span class="chip-main">${pill(found, found ? "✓" : "✕")} ${label}
        <code>${found ? esc(shortPath(dir, 48)) : "no encontrada"}</code>${srcTag}</span>
      <span class="chip-sub">clic para buscar</span>
    </span>`;
  el.title = found ? dir : `${label}: no encontrada — clic para buscarla manualmente`;
  el.onclick = async () => {
    const picked = await call("pick_folder");
    if (!picked) return;
    await call("set_path_override", { gameId, kind, path: picked }, "Ruta manual guardada.");
    await refresh();
  };
}

async function renderSteamAsk(gameId) {
  const row = $("row-steamask");
  const vrRow = $("row-steamvr");
  const vrHint = $("steam-vr-hint");
  if (vrHint) vrHint.hidden = gameId !== "skyrim_vr";
  let st;
  try {
    st = await invoke("steam_ask_status", { gameId });
  } catch (e) {
    row.innerHTML = `<span class="lbl">Pregunta en Steam</span>${pill(false, "✕")}<code>error: ${esc(e)}</code>`;
    if (vrRow) { vrRow.hidden = true; vrRow.innerHTML = ""; }
    return;
  }
  const state = st.enabled ? pill(true, "✓ instalada")
    : st.vr_enabled ? pill(false, "— inactiva (SteamVR)")
    : st.custom ? pill(false, "! personalizada") : pill(false, "✕ no instalada");
  const btn = st.enabled
    ? `<button data-ask="off">Quitar</button>`
    : `<button data-ask="on">Añadir</button>`;
  const gameName = gameId === "skyrim_vr" ? "Skyrim VR"
    : gameId === "skyrim_se" ? "Skyrim Special Edition" : gameId;
  const clearCustomBtn = st.custom
    ? `<button class="danger-ghost" data-clearopt="1" title="Borrar las opciones de lanzamiento personalizadas de este juego en Steam">Borrar opciones personalizadas</button>`
    : "";
  const customNote = st.custom && st.custom_value
    ? `<span class="src" title="${esc(st.custom_value)}">personalizadas: ${esc(shortPath(st.custom_value, 30))}</span>`
    : "";
  const clearCustom = async () => {
    const current = st.custom_value ? `\n\nOpciones actuales:\n${st.custom_value}` : "";
    const keepNote = (st.vr_enabled || st.enabled)
      ? "\n\nLa integración de Northforge con Steam seguirá activa."
      : "";
    const ok = await confirmDialog({
      title: "Borrar opciones personalizadas",
      body: `Se borrarán TODAS las opciones de lanzamiento personalizadas de ${gameName} en Steam (LaunchOptions).${current}${keepNote}\n\nSi necesitas esos ajustes (rendimiento, streaming, etc.), tendrás que volver a añadirlos a mano en Steam.\n\n¿Continuar?`,
      ok: "Borrar opciones",
    });
    if (ok !== "ok") return;
    try {
      const msg = await call("steam_clear_launch_options", { gameId });
      setStatus(msg, "ok");
    } catch { /* ya mostrado */ }
    await refresh(false);
  };
  row.innerHTML = `<span class="lbl">Pregunta en Steam</span>${state}
    <code title="${esc(st.script)}">${esc(shortPath(st.script, 40))}</code>
    ${customNote}${st.steam_running ? `<span class="src">Steam abierto</span>` : ""}${btn}${clearCustomBtn}`;
  row.querySelector("[data-ask]").addEventListener("click", async () => {
    try {
      const msg = await call("steam_ask_set", { gameId, enable: st.enabled === false });
      setStatus(msg, "ok");
    } catch { /* ya mostrado */ }
    await refresh(false);
  });
  const askClear = row.querySelector("[data-clearopt]");
  if (askClear) askClear.addEventListener("click", clearCustom);

  if (!vrRow) return;
  if (gameId !== "skyrim_vr") {
    vrRow.hidden = true;
    vrRow.innerHTML = "";
    return;
  }
  vrRow.hidden = false;
  const vrState = st.vr_enabled ? pill(true, "✓ activado")
    : st.enabled ? pill(false, "— inactivo (Pregunta)")
    : st.custom ? pill(false, "! personalizada") : pill(false, "✕ no activado");
  const vrBtn = st.vr_enabled
    ? `<button data-vrset="off">Quitar</button>`
    : `<button data-vrset="on" title="Al pulsar Jugar en Steam (también desde el visor) monta el overlay del perfil activo y lanza con SKSE">Agregar inicio a SteamVR</button>`;
  const vrc = st.custom ? clearCustomBtn : "";
  vrRow.innerHTML = `<span class="lbl">Inicio desde SteamVR</span>${vrState}
    <code title="${esc(st.vr_script)}">${esc(shortPath(st.vr_script, 40))}</code>
    ${customNote}${st.steam_running ? `<span class="src">Steam abierto</span>` : ""}${vrBtn}${vrc}`;
  vrRow.querySelector("[data-vrset]").addEventListener("click", async () => {
    try {
      const msg = await call("steam_vr_set", { gameId, enable: st.vr_enabled === false });
      setStatus(msg, "ok");
    } catch { /* ya mostrado */ }
    await refresh(false);
  });
  const vrClear = vrRow.querySelector("[data-clearopt]");
  if (vrClear) vrClear.addEventListener("click", clearCustom);
}

function pathRow(label, dir, source, kind) {  const found = !!dir;
  const srcTag = source === "manual" ? `<span class="src">manual</span>`
    : source === "auto" ? `<span class="src">auto</span>`
    : source === "manual-missing" ? `<span class="src">manual (rota)</span>` : "";
  const clearBtn = source.startsWith("manual")
    ? `<button class="ghost" data-clear="${kind}">Quitar</button>` : "";
  const shown = found ? `<code title="${esc(dir)}">${esc(shortPath(dir))}</code>` : "—";
  return `<span class="lbl">${label}</span>
    ${pill(found, found ? "✓" : "✕")}
    ${shown}${srcTag}
    <button data-pick="${kind}">Elegir…</button>${clearBtn}`;
}

async function renderOverview(o) {
  lastOverview = o;
  const gs = $("game-select");
  gs.innerHTML = (o.games || [])
    .map((g) => `<option value="${esc(g.id)}">${esc(g.name)}</option>`)
    .join("");
  gs.value = o.game_id;
  const ps = $("profile-select");
  ps.innerHTML = o.profiles.map((p) => `<option value="${esc(p)}">${esc(p)}</option>`).join("");
  if (!o.profiles.includes(o.profile)) {
    ps.innerHTML += `<option value="${esc(o.profile)}">${esc(o.profile)}</option>`;
  }
  ps.value = o.profile;
  $("launch-via").value = o.launch_via || "skse";
  const skseFlag = $("skse-flag");
  if ($("launch-via").value === "skse" && !o.skse_installed) {
    skseFlag.textContent = "SKSE no instalado";
    skseFlag.style.color = "var(--accent-warn)";
  } else {
    skseFlag.textContent = "";
  }
  $("root-path").textContent = o.mods_root;
  $("root-path").title = o.mods_root;

  // Tira de rutas: el propio label es botón para buscar manualmente.
  renderChip("chip-install", "Instalación", o.install_dir, o.install_source, "install", o.game_id);
  renderChip("chip-prefix", "Prefix Proton", o.prefix_dir, o.prefix_source, "prefix", o.game_id);

  // Banner solo si falta alguna ruta o hay resto colgado.
  const banner = $("warn-banner");
  banner.innerHTML = "";
  const problems = [];
  if (!o.install_dir) problems.push("instalación no encontrada");
  if (!o.prefix_dir) problems.push("prefix Proton no encontrado (lanza el juego una vez en Steam)");
  if (problems.length) {
    banner.hidden = false;
    banner.append("⚠ " + problems.join(" · ") + " — revisa ⚙ Ajustes. ");
  }
  if (o.needs_recovery) {
    banner.hidden = false;
    banner.append("⚠ Resto de overlay colgado detectado. ");
    const b = document.createElement("button");
    b.textContent = "Recuperar";
    b.addEventListener("click", async () => {
      try {
        const msg = await call("unmount_overlay");
        setStatus(msg, "ok");
      } catch { /* ya mostrado */ }
      await refresh(false);
    });
    banner.append(b);
  }
  if (!problems.length && !o.needs_recovery) banner.hidden = true;

  // Aviso informativo mientras hay overlay: los cambios aplican al remontar.
  $("mounted-banner").hidden = !o.mounted;

  // Modal de ajustes.
  $("row-install").innerHTML = pathRow("Instalación", o.install_dir, o.install_source, "install");
  $("row-prefix").innerHTML = pathRow("Prefix Proton", o.prefix_dir, o.prefix_source, "prefix");
  await renderSteamAsk(o.game_id);
  document.querySelectorAll("[data-pick]").forEach((b) =>
    b.addEventListener("click", async () => {
      const dir = await call("pick_folder");
      if (!dir) return;
      await call("set_path_override", { gameId: o.game_id, kind: b.dataset.pick, path: dir }, "Ruta manual guardada.");
      await refresh();
    })
  );
  document.querySelectorAll("[data-clear]").forEach((b) =>
    b.addEventListener("click", async () => {
      await call("set_path_override", { gameId: o.game_id, kind: b.dataset.clear, path: null }, "Override eliminado.");
      await refresh();
    })
  );
  $("mount-hint").textContent = o.suggested_data_dir
    ? `Destino del overlay: ${shortPath(o.suggested_data_dir, 60)} (se aparta el original y se restaura al desmontar)`
    : "Sin directorio Data detectado.";
  $("mount-hint").title = o.suggested_data_dir || "";

  const kindTag = o.mounted && o.mount_kind ? ` (${o.mount_kind === "game" ? "juego" : o.mount_kind})` : "";
  const staleTag = o.mounted && o.mount_stale ? ` · <b style="color:var(--accent-warn)">cambios pendientes</b>` : "";
  $("ov-state").innerHTML = o.mounted
    ? `Overlay: <b style="color:#5fd39a">montado${kindTag}</b>${staleTag} en <code title="${esc(o.mount_target || "")}">${esc(shortPath(o.mount_target || "", 40))}</code>`
    : "Overlay: no montado";
}

function filteredMods(mods) {
  if (!searchTerm) return mods;
  const t = searchTerm.toLowerCase();
  return mods.filter((m) => m.name.toLowerCase().includes(t) || m.id.toLowerCase().includes(t));
}

function pruneModSelection() {
  const ids = new Set(lastMods.map((m) => m.id));
  for (const id of [...selectedModIds]) if (!ids.has(id)) selectedModIds.delete(id);
  if (selAnchor && !ids.has(selAnchor)) selAnchor = null;
}

function clearModSelection() {
  selectedModIds.clear();
  selAnchor = null;
  applyModSelectionUi();
}

function applyModSelectionUi() {
  const root = $("mods-root");
  if (root) {
    root.querySelectorAll("tbody tr[data-id]").forEach((r) =>
      r.classList.toggle("selected", selectedModIds.has(r.dataset.id))
    );
  }
  const n = selectedModIds.size;
  const bar = $("mods-selection");
  if (bar) bar.hidden = n === 0;
  const cnt = $("sel-count");
  if (cnt) cnt.textContent = n === 1 ? "1 seleccionado" : `${n} seleccionados`;
}

function selectedIdsInOrder() {
  return lastMods.map((m) => m.id).filter((id) => selectedModIds.has(id));
}

function renderMods(mods) {
  lastMods = mods;
  pruneModSelection();
  const root = $("mods-root");
  const actives = mods.filter((m) => m.active).length;
  $("counts").textContent = `${actives} activos de ${mods.length}`;
  $("mods-count").textContent = `${actives} activos de ${mods.length}`;
  // Switch maestro tri-estado: todo / nada / mixto.
  const master = $("mods-master");
  master.setAttribute("aria-checked", mods.length > 0 && actives === mods.length ? "true" : "false");
  master.classList.toggle("indeterminate", actives > 0 && actives < mods.length);
  const list = filteredMods(mods);
  if (!mods.length) {
    root.innerHTML = '<p class="hint">Sin mods. Pulsa + Añadir mod o suelta un .zip/.7z/.rar aquí.</p>';
    applyModSelectionUi();
    return;
  }
  if (!list.length) {
    root.innerHTML = '<p class="hint">Sin resultados para la búsqueda.</p>';
    applyModSelectionUi();
    return;
  }
  const tb = list
    .map((m) => {
      const rank = m.active ? lastMods.filter((x) => x.active).findIndex((x) => x.id === m.id) + 1 : 0;
      const nameTitle = m.aliased ? `Nombre original: ${m.id}` : "Doble clic o ✎ para renombrar";
      return `<tr draggable="true" data-id="${esc(m.id)}" class="${m.active ? "active" : ""}${selectedModIds.has(m.id) ? " selected" : ""}">
        <td class="pos" title="${m.active ? `Carga ${rank}º (1 = primero)` : "Deshabilitado"}">${m.active ? rank : "—"}</td>
        <td class="handle" title="Arrastrar para reordenar">⠿</td>
        <td><button class="switch" role="switch" aria-checked="${m.active}" data-act="${esc(m.id)}" title="${m.active ? "Deshabilitar" : "Habilitar"}"></button></td>
        <td class="name" data-name="${esc(m.id)}" title="${esc(nameTitle)}">${esc(m.name)}${m.aliased ? " ✎" : ""}</td>
        <td><code>${esc(m.id)}</code></td>
        <td class="ver" data-version="${esc(m.id)}" title="Doble clic para editar la versión">${esc(m.version)}</td>
        <td class="rowbtns"><button class="row-rename" data-rename="${esc(m.id)}" title="Renombrar (solo visible)">✎</button><button class="row-open" data-open="${esc(m.id)}" title="Abrir carpeta del mod">📁</button><button class="row-del" data-del="${esc(m.id)}" title="Eliminar del disco">✕</button></td>
      </tr>`;
    })
    .join("");
  root.innerHTML = `<table><thead><tr>
      <th title="1 = carga primero, el último gana conflictos">N.º</th><th></th><th></th><th>Nombre</th><th>ID</th><th>Versión</th><th></th>
    </tr></thead><tbody>${tb}</tbody></table>`;

  root.querySelectorAll("[data-act]").forEach((sw) =>
    sw.addEventListener("click", async () => {
      const on = sw.getAttribute("aria-checked") !== "true";
      await mutate(on ? "Mod habilitado" : "Mod deshabilitado", () =>
        call("set_active", { id: sw.dataset.act, active: on }));
    })
  );

  root.querySelectorAll("[data-del]").forEach((b) =>
    b.addEventListener("click", async () => {
      const m = lastMods.find((x) => x.id === b.dataset.del);
      const name = m ? m.name : b.dataset.del;
      const ok = await confirmDialog({
        title: "Eliminar mod",
        body: `Eliminar "${name}" del disco?\n\nEsta acción no se puede deshacer.`,
        ok: "Eliminar",
      });
      if (ok !== "ok") return;
      await mutate("Mod eliminado", () => call("remove_mod", { id: b.dataset.del }));
    })
  );

  root.querySelectorAll("[data-open]").forEach((b) =>
    b.addEventListener("click", async () => {
      try {
        const dir = await call("open_mod_dir", { id: b.dataset.open });
        setStatus(`Abierto: ${dir}`, "ok");
      } catch { /* ya mostrado */ }
    })
  );

  // Renombrado inline (alias solo visible; el ID interno no cambia).
  const startRename = (id) => {
    const cell = root.querySelector(`[data-name="${CSS.escape(id)}"]`);
    if (!cell || cell.querySelector("input")) return;
    const m = lastMods.find((x) => x.id === id);
    const input = document.createElement("input");
    input.type = "text";
    input.value = m ? m.name : id;
    input.className = "rename-input";
    input.title = "Enter guarda · Esc cancela (vacío = quitar alias)";
    cell.textContent = "";
    cell.append(input);
    input.focus();
    input.select();
    let done = false;
    const finish = async (save) => {
      if (done) return;
      done = true;
      const alias = save ? input.value.trim() : null;
      if (save) {
        try {
          await call("rename_mod", { id, alias: alias || null });
          setStatus(alias ? `Alias guardado.` : `Alias quitado.`, "ok");
        } catch { /* ya mostrado */ }
      }
      await refresh(false);
    };
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") finish(true);
      else if (e.key === "Escape") finish(false);
      e.stopPropagation();
    });
    input.addEventListener("blur", () => finish(true));
  };
  root.querySelectorAll("[data-rename]").forEach((b) =>
    b.addEventListener("click", (e) => { e.stopPropagation(); startRename(b.dataset.rename); })
  );
  root.querySelectorAll("[data-name]").forEach((cell) =>
    cell.addEventListener("dblclick", () => startRename(cell.dataset.name))
  );

  // Edición inline de versión (doble clic en la celda Versión).
  const startVersionEdit = (id) => {
    const cell = root.querySelector(`[data-version="${CSS.escape(id)}"]`);
    if (!cell || cell.querySelector("input")) return;
    const m = lastMods.find((x) => x.id === id);
    const input = document.createElement("input");
    input.type = "text";
    input.value = m ? m.version : "";
    input.className = "rename-input";
    input.title = "Enter guarda · Esc cancela";
    cell.textContent = "";
    cell.append(input);
    input.focus();
    input.select();
    let done = false;
    const finish = async (save) => {
      if (done) return;
      done = true;
      if (save) {
        try {
          await call("set_mod_version", { id, version: input.value });
          setStatus("Versión guardada.", "ok");
        } catch { /* ya mostrado */ }
      }
      await refresh(false);
    };
    input.addEventListener("click", (e) => e.stopPropagation());
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") finish(true);
      else if (e.key === "Escape") finish(false);
      e.stopPropagation();
    });
    input.addEventListener("blur", () => finish(true));
  };
  root.querySelectorAll("[data-version]").forEach((cell) =>
    cell.addEventListener("dblclick", (e) => { e.stopPropagation(); startVersionEdit(cell.dataset.version); })
  );

  // Drag & drop para reordenar (solo activos).
  const rows = [...root.querySelectorAll("tbody tr")];
  // Selección con clic en la fila: clic = solo esa; Ctrl/Cmd = alterna; Shift = rango.
  rows.forEach((r) => {
    r.addEventListener("click", (e) => {
      if (e.target.closest("button,input")) return;
      const id = r.dataset.id;
      if (e.shiftKey && selAnchor) {
        const ids = rows.map((x) => x.dataset.id);
        const a = ids.indexOf(selAnchor);
        const b = ids.indexOf(id);
        if (a >= 0 && b >= 0) {
          if (!(e.ctrlKey || e.metaKey)) selectedModIds.clear();
          for (let i = Math.min(a, b); i <= Math.max(a, b); i++) selectedModIds.add(ids[i]);
        } else {
          selectedModIds.clear();
          selectedModIds.add(id);
          selAnchor = id;
        }
      } else if (e.ctrlKey || e.metaKey) {
        if (selectedModIds.has(id)) selectedModIds.delete(id);
        else selectedModIds.add(id);
        selAnchor = id;
      } else {
        selectedModIds.clear();
        selectedModIds.add(id);
        selAnchor = id;
      }
      applyModSelectionUi();
    });
  });
  let dragId = null;
  rows.forEach((r) => {
    r.addEventListener("dragstart", (e) => {
      // No arrastrar desde botones ni edición de nombre.
      if (e.target.closest("button,input")) { e.preventDefault(); return; }
      dragId = r.dataset.id;
      r.classList.add("dragging");
      // Sin setData WebKitGTK no dispara `drop` (la fila "se mueve" pero no suelta).
      e.dataTransfer.setData("text/plain", dragId);
      e.dataTransfer.effectAllowed = "move";
    });
    r.addEventListener("dragend", () => {
      dragId = null;
      r.classList.remove("dragging");
      root.querySelectorAll(".dragover").forEach((x) => x.classList.remove("dragover"));
    });
    r.addEventListener("dragover", (e) => {
      if (!dragId) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      r.classList.add("dragover");
    });
    r.addEventListener("dragleave", () => r.classList.remove("dragover"));
    r.addEventListener("drop", async (e) => {
      e.preventDefault();
      e.stopPropagation();
      r.classList.remove("dragover");
      const targetId = r.dataset.id;
      if (!dragId || dragId === targetId) { dragId = null; return; }
      // Orden completo (activos y desactivados): desactivar no mueve de sitio.
      const all = lastMods.map((m) => m.id);
      const from = all.indexOf(dragId);
      let to = all.indexOf(targetId);
      if (from < 0 || to < 0) {
        dragId = null;
        return;
      }
      all.splice(from, 1);
      const rect = r.getBoundingClientRect();
      if (e.clientY > rect.top + rect.height / 2) to += 1;
      all.splice(Math.min(to, all.length), 0, dragId);
      dragId = null;
      await mutate("Orden guardado", () => call("set_full_order", { ids: all }));
    });
  });
  // Soltar bajo la última fila = mover al final de la lista completa.
  const tbody = root.querySelector("tbody");
  tbody.addEventListener("dragover", (e) => {
    if (!dragId) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
  });
  tbody.addEventListener("drop", async (e) => {
    if (e.target.closest("tr") || !dragId) return;
    e.preventDefault();
    const all = lastMods.map((m) => m.id);
    const from = all.indexOf(dragId);
    if (from < 0) { dragId = null; return; }
    all.splice(from, 1);
    all.push(dragId);
    dragId = null;
    await mutate("Orden guardado", () => call("set_full_order", { ids: all }));
  });
  applyModSelectionUi();
}

function esc(s) {
  return String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
}

/// Ejecuta `fn` con overlay bloqueante ("Agregando mod…"). Serializa
/// operaciones: si hay una en curso, avisa y no hace nada.
let BUSY = false;
async function withBusy(msg, fn) {
  if (BUSY) {
    setStatus("Ya hay una operación en curso, espera…", "warn");
    return;
  }
  BUSY = true;
  $("busy-text").textContent = msg;
  $("busy-overlay").hidden = false;
  // El overlay no cubre diálogos modales (top layer): deshabilitar sus botones.
  const fzBtns = [...document.querySelectorAll("#fomod-dialog button")];
  fzBtns.forEach((b) => (b.disabled = true));
  try {
    return await fn();
  } finally {
    $("busy-overlay").hidden = true;
    fzBtns.forEach((b) => (b.disabled = false));
    BUSY = false;
  }
}

/// Aviso de duplicado: true = seguir (se aplicará sufijo -2), false = abortar.
async function checkDuplicate(modId) {
  const exists = await call("mod_exists", { modId });
  if (!exists) return true;
  const choice = await confirmDialog({
    title: "Mod duplicado",
    body: `«${modId}» ya existe. ¿Duplicarlo? Se guardará con otro ID (-2).`,
    ok: "Duplicar",
    cancel: "Cancelar",
  });
  return choice === "ok";
}

/// Confirmación con modal propio (no depende de diálogos nativos del webview).
/// Resuelve siempre 'ok' | 'alt' | null (cancelar/Esc = no hacer nada).
function confirmDialog({ title = "Confirmar", body = "", ok = "Aceptar", alt = null, cancel = "Cancelar" } = {}) {
  return new Promise((resolve) => {
    $("cf-title").textContent = title;
    $("cf-body").textContent = body;
    const dlg = $("confirm-dialog");
    const okB = $("cf-ok"), altB = $("cf-alt"), cancelB = $("cf-cancel");
    okB.textContent = ok;
    cancelB.textContent = cancel;
    const hasAlt = !!alt;
    altB.hidden = !hasAlt;
    if (hasAlt) altB.textContent = alt;
    const done = (v) => {
      okB.onclick = altB.onclick = cancelB.onclick = dlg.oncancel = null;
      if (dlg.open) dlg.close();
      resolve(v);
    };
    okB.onclick = () => done("ok");
    altB.onclick = () => done("alt");
    cancelB.onclick = () => done(null);
    dlg.oncancel = () => done(null);
    dlg.showModal();
  });
}

async function refresh(showOk = true) {
  const o = await call("get_overview");
  await renderOverview(o);
  renderMods(await call("list_mods"));
  updateOverlayButton(o);
  // Plugins se carga siempre: el switch maestro del encabezado debe reflejar
  // el estado real aunque el panel esté plegado (p. ej. al iniciar la app).
  await loadPlugins().catch(() => {});
  if ($("tools-panel").open) await loadToolsMain().catch(() => {});
  if (showOk) setStatus("Listo.", "");
}

/// El overlay es un solo estado: el botón alterna montar/desmontar.
function updateOverlayButton(o) {
  const b = $("btn-overlay");
  if (!b) return;
  b.classList.remove("success-ghost", "danger-ghost");
  if (o.mounted) {
    b.textContent = "Desmontar overlay";
    b.classList.add("danger-ghost");
    b.title = `Montado en ${o.mount_target || ""}`;
  } else if (o.needs_recovery) {
    b.textContent = "Recuperar overlay";
    b.classList.add("danger-ghost");
    b.title = "Resto de overlay colgado: recuperar el Data original";
  } else {
    b.textContent = "Montar overlay";
    b.classList.add("success-ghost");
    b.title = "Montar el overlay de producción sobre el Data del juego";
  }
}

// ---------- eventos ----------

$("game-select").addEventListener("change", async (e) => {
  await call("switch_game", { gameId: e.target.value }, "Juego cambiado.");
  clearModSelection();
  await refresh(false);
});

$("profile-select").addEventListener("change", async (e) => {
  try {
    const msg = await call("switch_profile", { name: e.target.value });
    setStatus(msg, "ok");
  } catch { /* ya mostrado */ }
  clearModSelection();
  await refresh(false);
});

// ---------- perfiles: gestionar desde el selector ----------

async function renderProfilesList() {
  const o = await call("get_overview");
  const box = $("profiles-list");
  box.innerHTML = o.profiles
    .map(
      (p) => `<div class="profile-row ${p === o.profile ? "is-current" : ""}" data-p="${esc(p)}">
        <span class="pname">${esc(p)}</span>
        ${
          p === o.profile
            ? '<span class="pcur">actual</span>'
            : '<button class="ghost" data-use>Usar</button><button class="danger-ghost" data-delp>Eliminar</button>'
        }
      </div>`
    )
    .join("") || '<p class="hint">Sin perfiles.</p>';
  box.querySelectorAll("[data-use]").forEach((b) =>
    b.addEventListener("click", async () => {
      const name = b.closest(".profile-row").dataset.p;
      try {
        const msg = await call("switch_profile", { name });
        setStatus(msg, "ok");
      } catch { /* ya mostrado */ }
      clearModSelection();
      await refresh(false);
      await renderProfilesList();
    })
  );
  box.querySelectorAll("[data-delp]").forEach((b) =>
    b.addEventListener("click", async () => {
      const name = b.closest(".profile-row").dataset.p;
      const ok = await confirmDialog({
        title: "Eliminar perfil",
        body: `Eliminar el perfil "${name}" con su overwrite, INIs y saves?\n\nLos mods instalados no se borran.`,
        ok: "Eliminar",
      });
      if (ok !== "ok") return;
      try {
        await call("delete_profile", { name });
        setStatus(`Perfil ${name} eliminado.`, "ok");
      } catch { /* ya mostrado */ }
      await refresh(false);
      await renderProfilesList();
    })
  );
}

$("btn-manage-profiles").addEventListener("click", async () => {
  $("profiles-dialog").showModal();
  await renderProfilesList();
});
$("btn-close-profiles").addEventListener("click", () => $("profiles-dialog").close());

$("btn-profile-create").addEventListener("click", async () => {
  const name = $("new-profile").value.trim();
  if (!name) { setStatus("Indica un nombre de perfil.", "err"); return; }
  try {
    await call("create_profile", { name, cloneCurrent: false });
    setStatus(`Perfil ${name} creado.`, "ok");
    $("new-profile").value = "";
  } catch { /* ya mostrado */ }
  await refresh(false);
  await renderProfilesList();
});

$("btn-profile-clone").addEventListener("click", async () => {
  const name = $("new-profile").value.trim();
  if (!name) { setStatus("Indica el nombre para el duplicado.", "err"); return; }
  try {
    await call("create_profile", { name, cloneCurrent: true });
    setStatus(`Perfil ${name} duplicado del actual.`, "ok");
    $("new-profile").value = "";
  } catch { /* ya mostrado */ }
  await refresh(false);
  await renderProfilesList();
});

$("search").addEventListener("input", (e) => {
  searchTerm = e.target.value.trim();
  renderMods(lastMods);
});

// ---------- acciones sobre la selección de mods ----------

function moveSelectedMods(mode) {
  const ids = lastMods.map((m) => m.id);
  if (!ids.length || !selectedModIds.size) return;
  const sel = new Set(ids.filter((id) => selectedModIds.has(id)));
  if (!sel.size) return;
  let next;
  if (mode === "top" || mode === "bottom") {
    const picked = ids.filter((id) => sel.has(id));
    const rest = ids.filter((id) => !sel.has(id));
    next = mode === "top" ? [...picked, ...rest] : [...rest, ...picked];
  } else if (mode === "up" || mode === "down") {
    next = [...ids];
    if (mode === "up") {
      for (let i = 1; i < next.length; i++) {
        if (sel.has(next[i]) && !sel.has(next[i - 1])) [next[i - 1], next[i]] = [next[i], next[i - 1]];
      }
    } else {
      for (let i = next.length - 2; i >= 0; i--) {
        if (sel.has(next[i]) && !sel.has(next[i + 1])) [next[i], next[i + 1]] = [next[i + 1], next[i]];
      }
    }
  } else return;
  if (next.join("\u0000") === ids.join("\u0000")) {
    setStatus("La selección ya está en esa posición.", "warn");
    return;
  }
  mutate("Orden guardado", () => call("set_full_order", { ids: next }));
}

$("sel-top").addEventListener("click", () => moveSelectedMods("top"));
$("sel-up").addEventListener("click", () => moveSelectedMods("up"));
$("sel-down").addEventListener("click", () => moveSelectedMods("down"));
$("sel-bottom").addEventListener("click", () => moveSelectedMods("bottom"));
$("sel-clear").addEventListener("click", () => clearModSelection());

$("sel-enable").addEventListener("click", async () => {
  const ids = selectedIdsInOrder();
  if (!ids.length) return;
  await mutate("Mods activados", () => call("set_mods_active", { ids, active: true }));
});
$("sel-disable").addEventListener("click", async () => {
  const ids = selectedIdsInOrder();
  if (!ids.length) return;
  await mutate("Mods desactivados", () => call("set_mods_active", { ids, active: false }));
});
$("sel-delete").addEventListener("click", async () => {
  const ids = selectedIdsInOrder();
  if (!ids.length) return;
  const names = ids.map((id) => (lastMods.find((m) => m.id === id) || {}).name || id);
  const preview = names.slice(0, 8).map((n) => `· ${n}`).join("\n");
  const extra = names.length > 8 ? `\n… y ${names.length - 8} más` : "";
  const ok = await confirmDialog({
    title: "Eliminar mods",
    body: `Eliminar ${names.length} mod(s) del disco?\n\n${preview}${extra}\n\nEsta acción no se puede deshacer.`,
    ok: "Eliminar",
  });
  if (ok !== "ok") return;
  await mutate("Mods eliminados", () => call("remove_mods", { ids }));
});

// Esc limpia la selección de mods (salvo que haya un diálogo abierto o se esté escribiendo).
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape" || !selectedModIds.size) return;
  if (document.querySelector("dialog[open]")) return;
  const t = e.target;
  if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.isContentEditable)) return;
  clearModSelection();
});

$("btn-detect-versions").addEventListener("click", async () => {
  try {
    const n = await call("redetect_mod_versions", {}, "");
    await refresh(false);
    setStatus(n ? `${n} versión(es) actualizada(s).` : "No se encontraron versiones nuevas.", n ? "ok" : "");
  } catch { /* ya mostrado */ }
});

// Switch maestro del panel Mods: activa/desactiva todos (sin plegar el panel).
$("mods-master").addEventListener("click", async (e) => {
  e.preventDefault();
  e.stopPropagation();
  if (!lastMods.length) return;
  const allActive = lastMods.every((m) => m.active);
  await mutate(allActive ? "Todos deshabilitados" : "Todos habilitados", () =>
    call("set_all_active", { active: !allActive }));
});

$("btn-settings").addEventListener("click", async () => {
  $("settings-dialog").showModal();
  await loadDisplaySettings();
});
$("btn-close-settings").addEventListener("click", () => $("settings-dialog").close());

// Pestañas de Ajustes.
document.querySelectorAll("#settings-dialog .tab").forEach((tab) =>
  tab.addEventListener("click", () => {
    document.querySelectorAll("#settings-dialog .tab").forEach((t) =>
      t.classList.toggle("active", t === tab));
    document.querySelectorAll("#settings-dialog .tab-panel").forEach((p) =>
      p.classList.toggle("active", p.dataset.panel === tab.dataset.tab));
  })
);

async function loadDisplaySettings() {
  const hint = $("display-hint");
  try {
    const d = await invoke("read_display_settings");
    $("disp-mode").value = d.mode;
    $("disp-w").value = d.width;
    $("disp-h").value = d.height;
    $("disp-vsync").checked = d.vsync;
    const avail = d.available;
    ["disp-mode", "disp-w", "disp-h", "disp-preset", "disp-vsync", "btn-display-apply"]
      .forEach((id) => { $(id).disabled = !avail; });
    hint.textContent = avail
      ? "Lee y escribe el *Prefs.ini del perfil actual."
      : "Sin INI todavía: lanza el juego una vez para generarlo.";
  } catch (e) {
    hint.textContent = `No se pudo leer pantalla: ${e}`;
  }
}

$("disp-preset").addEventListener("change", (e) => {
  const [w, h] = (e.target.value || "").split("x");
  if (w && h) {
    $("disp-w").value = w;
    $("disp-h").value = h;
  }
  e.target.value = "";
});

$("btn-display-apply").addEventListener("click", async () => {
  const w = +$("disp-w").value, h = +$("disp-h").value;
  if (!w || !h) {
    setStatus("Indica ancho y alto válidos.", "err");
    return;
  }
  try {
    await call("write_display_settings", {
      mode: $("disp-mode").value, width: w, height: h, vsync: $("disp-vsync").checked,
    }, "Pantalla guardada (perfil actual).");
    await loadDisplaySettings();
  } catch { /* ya mostrado */ }
});

$("btn-logs").addEventListener("click", async () => {
  try {
    const dir = await call("open_logs_dir");
    setStatus(`Carpeta de logs: ${dir}`, "ok");
  } catch { /* ya mostrado */ }
});

// ---------- herramientas externas (panel principal) ----------

async function loadToolsMain() {
  try {
    renderToolsMain(await call("get_tools"));
  } catch { /* ya mostrado */ }
}

function renderToolsMain(tools) {
  $("tools-count").textContent = tools.length;
  const box = $("tools-root");
  if (!tools.length) {
    box.innerHTML = '<p class="hint">Sin herramientas. Arrastra un .exe aquí o pulsa + Añadir herramienta…</p>';
    return;
  }
  box.innerHTML = `<table><thead><tr>
      <th>Herramienta</th><th>Exe</th><th>Argumentos</th><th></th>
    </tr></thead><tbody>${tools.map((t) => `<tr>
      <td class="name" data-tool-name="${esc(t.name)}" title="Doble clic para renombrar">${esc(t.name)}</td>
      <td><code title="${esc(t.path)}">${esc(shortPath(t.path, 38))}</code></td>
      <td><input class="tool-args" data-tool-args="${esc(t.name)}" type="text" value="${esc(t.args || "")}" placeholder="args…" title="Enter guarda" /></td>
      <td class="rowbtns"><button class="secondary" data-run-tool="${esc(t.name)}" title="Ejecutar con el overlay montado">▶</button><button class="row-del" data-del-tool="${esc(t.name)}" title="Quitar del registro">✕</button></td>
    </tr>`).join("")}</tbody></table>`;

  box.querySelectorAll("[data-run-tool]").forEach((b) =>
    b.addEventListener("click", async () => {
      // Guardia como al lanzar el juego: sin overlay (o con cambios
      // pendientes) se ofrece montar/remontar antes de ejecutar.
      const o = lastOverview || (await call("get_overview"));
      const needsRemount = o.mounted && o.mount_stale;
      if (needsRemount || !o.mounted) {
        const choice = await confirmDialog({
          title: "Preparar herramienta",
          body: needsRemount
            ? `${b.dataset.runTool} necesita el overlay al día: hay cambios pendientes.\n\n¿Remontar y ejecutar?`
            : `${b.dataset.runTool} necesita el overlay montado para ver el Data modeado.\n\n¿Montarlo y ejecutar?`,
          ok: needsRemount ? "Remontar y ejecutar" : "Montar y ejecutar",
          cancel: "Cancelar",
        });
        if (choice !== "ok") {
          setStatus("Ejecución cancelada.", "");
          return;
        }
        try {
          if (needsRemount) await call("unmount_overlay");
          await call("mount_game");
          await refresh(false);
        } catch {
          setStatus("No se pudo preparar el overlay (ver estado).", "err");
          await refresh(false);
          return;
        }
      }
      setStatus(`Ejecutando ${b.dataset.runTool}… (puede tardar minutos)`);
      try {
        const r = await call("run_tool_cmd", { name: b.dataset.runTool });
        setStatus(`Fin (exit=${r.code ?? "?"}): ${r.new_files} nuevos en overwrite. Log: ${r.log}`, r.code === 0 ? "ok" : "warn");
      } catch { /* ya mostrado */ }
      await refresh(false);
    })
  );
  box.querySelectorAll("[data-del-tool]").forEach((b) =>
    b.addEventListener("click", async () => {
      const ok = await confirmDialog({
        title: "Quitar herramienta",
        body: `Quitar "${b.dataset.delTool}" del registro?\n\nNo borra su exe.`,
        ok: "Quitar",
      });
      if (ok !== "ok") return;
      try {
        await call("remove_tool", { name: b.dataset.delTool });
        setStatus("Herramienta eliminada.", "ok");
      } catch { /* ya mostrado */ }
      await loadToolsMain();
    })
  );
  // Args inline: Enter guarda (vía blur → change una sola vez).
  box.querySelectorAll("[data-tool-args]").forEach((inp) => {
    inp.addEventListener("keydown", (e) => {
      if (e.key === "Enter") inp.blur();
      e.stopPropagation();
    });
    inp.addEventListener("change", async () => {
      try {
        await call("update_tool", { name: inp.dataset.toolArgs, args: inp.value.trim() });
        setStatus("Argumentos guardados.", "ok");
      } catch { /* ya mostrado */ }
    });
  });
  // Renombrado inline con doble clic (igual que los mods).
  const startToolRename = (name) => {
    const cell = box.querySelector(`[data-tool-name="${CSS.escape(name)}"]`);
    if (!cell || cell.querySelector("input")) return;
    const input = document.createElement("input");
    input.type = "text";
    input.value = name;
    input.className = "rename-input";
    cell.textContent = "";
    cell.append(input);
    input.focus();
    input.select();
    let done = false;
    const finish = async (save) => {
      if (done) return;
      done = true;
      if (save && input.value.trim() && input.value.trim() !== name) {
        try {
          await call("update_tool", { name, newName: input.value.trim() });
          setStatus("Herramienta renombrada.", "ok");
        } catch { /* ya mostrado */ }
      }
      await loadToolsMain();
    };
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") finish(true);
      else if (e.key === "Escape") finish(false);
      e.stopPropagation();
    });
    input.addEventListener("blur", () => finish(true));
  };
  box.querySelectorAll("[data-tool-name]").forEach((cell) =>
    cell.addEventListener("dblclick", () => startToolRename(cell.dataset.toolName))
  );
}

/// Nombre bonito desde la ruta del exe ("BodySlide.exe" -> "BodySlide").
function prettyExeName(path) {
  const base = path.split(/[\\/]/).pop() || "";
  return base.replace(/\.exe$/i, "").replace(/[_-]+/g, " ").trim() || "Herramienta";
}

async function uniqueToolName(base) {
  const existing = new Set((await call("get_tools")).map((t) => t.name));
  let name = base, n = 2;
  while (existing.has(name)) name = `${base}-${n++}`;
  return name;
}

/// Registra un exe (drop o picker) con nombre derivado y args vacíos.
async function registerExe(path) {
  const name = await uniqueToolName(prettyExeName(path));
  await call("add_tool", { name, path, args: "" }, `Herramienta registrada: ${name} (edita sus args en su fila).`);
  $("tools-panel").open = true;
  await loadToolsMain().catch(() => {});
}

$("btn-tool-add-main").addEventListener("click", async () => {
  const p = await call("pick_exe_file");
  if (!p) return;
  try {
    await registerExe(p);
  } catch { /* ya mostrado */ }
});

$("tools-panel").addEventListener("toggle", (e) => {
  if (e.target.open) loadToolsMain();
});

$("btn-ingest").addEventListener("click", async () => {
  const archive = $("ing-archive").value.trim();
  const mod_id = $("ing-id").value.trim();
  const name = $("ing-name").value.trim() || mod_id;
  const version = $("ing-version").value.trim() || "1.0";
  if (!archive || !mod_id) {
    setStatus("Indica archivo e ID.", "err");
    return;
  }
  await withBusy("Agregando mod…", async () => {
    if (!(await checkDuplicate(mod_id))) return;
    await ingestAndActivate(archive, mod_id, name, version);
  });
  $("settings-dialog").close();
});

/// Ingiere, activa y auto-sincroniza. Sufijo -2, -3… si el ID existe.
async function ingestAndActivate(archive, mod_id, name, version) {
  setStatus("Ingiriendo… (puede tardar)");
  try {
    const m = await call("ingest_mod", { archive, modId: await uniqueId(mod_id), name, version });
    await activateAndSync(m.id, "ingerido");
  } catch {
    await refresh(false);
  }
}

async function uniqueId(base) {
  const existing = new Set((await call("list_mods")).map((m) => m.id));
  let id = base, n = 2;
  while (existing.has(id)) id = `${base}-${n++}`;
  return id;
}

async function activateAndSync(id, what) {
  try {
    await call("set_active", { id, active: true });
  } catch {
    await refresh(false);
    return;
  }
  try {
    const r = await invoke("sync_plugins_cmd");
    setStatus(`Mod ${id} ${what} y activado. ✓ ${r.count} plugins sincronizados.`, "ok");
  } catch (e) {
    setStatus(`Mod ${id} ${what} y activado. ⚠ plugins.txt no sincronizado: ${e}`, "warn");
  }
  await refresh(false);
}

/// Flujo prepare: analiza una vez y deriva a plain o al wizard FOMOD.
async function prepareAndInstall(archive) {
  await withBusy("Analizando archivo…", async () => {
    setStatus("Analizando archivo…");
    let prep;
    try {
      prep = await call("prepare_ingest", { archive });
    } catch {
      return; // call() ya mostró el error
    }
    if (prep.kind !== "fomod" || !prep.fomod) {
      if (!(await checkDuplicate(prep.suggest.id))) {
        await call("cancel_ingest", { stagingId: prep.staging_id }).catch(() => {});
        return;
      }
      setStatus("Ingiriendo… (puede tardar)");
      try {
        const m = await call("finish_plain_ingest", {
          stagingId: prep.staging_id,
          modId: await uniqueId(prep.suggest.id),
          name: prep.suggest.name,
          version: prep.suggest.version,
        });
        await activateAndSync(m.id, "ingerido");
      } catch {
        await call("cancel_ingest", { stagingId: prep.staging_id }).catch(() => {});
        await refresh(false);
      }
      return;
    }
    openFomodWizard(prep);
  });
}

async function pickAndAddMod() {
  const path = await call("pick_archive_file");
  if (!path) return; // cancelado
  await prepareAndInstall(path);
}

$("btn-pick").addEventListener("click", pickAndAddMod);

// Drop de .zip/.7z/.rar (ingesta) y .exe (registro de herramienta).
async function setupFileDrop() {
  const ev = window.__TAURI__?.event;
  if (!ev) return;
  const overlay = $("drop-overlay");
  let depth = 0;
  await ev.listen("tauri://drag-enter", () => { depth++; overlay.hidden = false; });
  await ev.listen("tauri://drag-leave", () => { if (--depth <= 0) { depth = 0; overlay.hidden = true; } });
  await ev.listen("tauri://drag-drop", async (e) => {
    depth = 0;
    overlay.hidden = true;
    const all = e.payload?.paths || [];
    const archives = all.filter((p) => /\.(zip|7z|rar)$/i.test(p));
    const exes = all.filter((p) => /\.exe$/i.test(p));
    if (!archives.length && !exes.length) {
      setStatus("Suelta un .zip/.7z/.rar para instalar o un .exe para registrarlo.", "err");
      return;
    }
    if (archives.length) {
      if (all.length > 1) setStatus("Varios archivos: se ingiere el primero.", "warn");
      await prepareAndInstall(archives[0]);
    }
    for (const exe of exes) {
      try {
        await registerExe(exe);
      } catch { /* ya mostrado */ }
    }
  });
}
setupFileDrop();

// ---------- wizard FOMOD ----------

let FZ = null; // { prep, stepIdx, selections: {gid: [oi]} }

function fzFlatGroups() {
  const out = [];
  FZ.prep.fomod.steps.forEach((s, si) => s.groups.forEach((g, gi) => out.push({ si, gi, g })));
  return out;
}

function fzGid(si, gi) {
  let n = 0;
  const steps = FZ.prep.fomod.steps;
  for (let i = 0; i < si; i++) n += steps[i].groups.length;
  return n + gi;
}

/// Flags de las selecciones actuales (para evaluar <visible>).
function fzFlags(selections) {
  const flags = {};
  fzFlatGroups().forEach(({ g }, gid) => {
    (selections[gid] || []).forEach((oi) => {
      const o = g.options[oi];
      if (o) (o.flags || []).forEach(([k, v]) => { flags[k] = v; });
    });
  });
  return flags;
}

function visMatches(vis, flags) {
  if (!vis) return true;
  if (vis.unsupported) return true;
  if (!vis.blocks || !vis.blocks.length) return true;
  return vis.blocks.some((b) => {
    const hits = (b.flags || []).map(([f, v]) => flags[f] === v);
    return (b.op || "and") === "or" ? hits.some(Boolean) : hits.every(Boolean);
  });
}

/// Evaluación ordenada (igual que el backend): flags fluyen hacia
/// adelante; poda selecciones de lo oculto. Devuelve {stepVisible, kept, flags}.
function fzEvaluate(selections) {
  const flags = {};
  const stepVisible = [];
  const kept = {};
  let gid = 0;
  FZ.prep.fomod.steps.forEach((s) => {
    if (!visMatches(s.visible, flags)) {
      stepVisible.push(false);
      gid += s.groups.length;
      return;
    }
    stepVisible.push(true);
    s.groups.forEach((g) => {
      if (!visMatches(g.visible, flags)) { gid++; return; }
      const chosen = selections[gid] || [];
      const keptOpts = chosen.filter((oi) => g.options[oi] && visMatches(g.options[oi].visible, flags));
      g.options.forEach((o, oi) => {
        if (o.required && visMatches(o.visible, flags) && !keptOpts.includes(oi)) keptOpts.push(oi);
      });
      keptOpts.sort((a, b) => a - b);
      keptOpts.forEach((oi) => (g.options[oi].flags || []).forEach(([k, v]) => { flags[k] = v; }));
      if (keptOpts.length) kept[gid] = keptOpts;
      gid++;
    });
  });
  return { stepVisible, kept, flags };
}

function fzVisibleList() {
  return fzEvaluate(FZ.selections).stepVisible
    .map((v, i) => (v ? i : -1)).filter((i) => i >= 0);
}

/// Poda selecciones ocultas y recoloca el paso si el actual se ocultó.
function fzSyncPrune() {
  const ev = fzEvaluate(FZ.selections);
  FZ.selections = ev.kept;
  const vis = ev.stepVisible;
  if (FZ.stepIdx < vis.length && !vis[FZ.stepIdx]) {
    let back = FZ.stepIdx;
    while (back >= 0 && !vis[back]) back--;
    FZ.stepIdx = back >= 0 ? back : vis.findIndex(Boolean);
  }
  return ev;
}

function openFomodWizard(prep) {
  FZ = { prep, stepIdx: 0, selections: {} };
  // Pre-selección: ExactlyOne -> primera; Required -> fijas.
  fzFlatGroups().forEach(({ g }, gid) => {
    const cur = [];
    g.options.forEach((o, oi) => { if (o.required) cur.push(oi); });
    if (g.kind === "exactly_one" && !cur.length && g.options.length) cur.push(0);
    if (cur.length) FZ.selections[gid] = cur;
  });
  $("fz-title").textContent = prep.fomod.name || "Instalador";
  loadFzImage($("fz-modimg"), prep.staging_id, prep.fomod.image);
  fzSyncPrune();
  const first = fzVisibleList()[0];
  FZ.stepIdx = first === undefined ? prep.fomod.steps.length : first;
  renderFzStep();
  const dlg = $("fomod-dialog");
  dlg.oncancel = () => { cancelFz(); };
  dlg.showModal();
}

async function cancelFz() {
  if (!FZ) return;
  const sid = FZ.prep.staging_id;
  FZ = null;
  if ($("fomod-dialog").open) $("fomod-dialog").close();
  await call("cancel_ingest", { stagingId: sid }).catch(() => {});
  await refresh(false);
}

/// Caché de imágenes del wizard (evita releer en cada render).
const fzImgCache = new Map();
function loadFzImage(el, stagingId, rel) {
  if (!rel) { el.hidden = true; el.removeAttribute("src"); return; }
  const key = `${stagingId}::${rel}`;
  if (fzImgCache.has(key)) {
    const uri = fzImgCache.get(key);
    if (uri) { el.src = uri; el.hidden = false; } else { el.hidden = true; }
    return;
  }
  invoke("fomod_image", { stagingId, rel })
    .then((uri) => { fzImgCache.set(key, uri); el.src = uri; el.hidden = false; })
    .catch(() => { fzImgCache.set(key, ""); el.hidden = true; el.removeAttribute("src"); });
}

function fzKindHint(kind) {
  return kind === "exactly_one" ? "Elige una" : kind === "at_most_one" ? "Una como mucho (o ninguna)" : "Marca las que quieras";
}

function renderFzStep() {
  const steps = FZ.prep.fomod.steps;
  const ev = fzEvaluate(FZ.selections);
  const visList = ev.stepVisible.map((v, i) => (v ? i : -1)).filter((i) => i >= 0);
  const last = FZ.stepIdx >= steps.length;
  if (!last && !ev.stepVisible[FZ.stepIdx]) {
    // Guardia: si el paso actual se ocultó, ir al visible más cercano.
    fzSyncPrune();
    return renderFzStep();
  }
  const pos = visList.indexOf(FZ.stepIdx);
  $("fz-step-label").textContent = last
    ? "Resumen"
    : `Paso ${pos + 1} de ${visList.length}`;
  const body = $("fz-body");
  body.innerHTML = "";
  $("fz-error").hidden = true;
  if (!last) {
    const step = steps[FZ.stepIdx];
    step.groups.forEach((g, gi) => {
      if (!visMatches(g.visible, ev.flags)) return;
      const gid = fzGid(FZ.stepIdx, gi);
      const div = document.createElement("div");
      div.className = "fz-group";
      const opts = g.options.map((o, oi) => {
        if (!visMatches(o.visible, ev.flags)) return "";
        const sel = (FZ.selections[gid] || []).includes(oi);
        const type = g.kind === "any" ? "checkbox" : "radio";
        return `<label class="fz-opt${sel ? " sel" : ""}">
          <input type="${type}" name="fz-g${gid}" data-g="${gid}" data-o="${oi}"
            ${sel ? "checked" : ""} ${o.required ? "disabled" : ""} />
          <img alt="" hidden />
          <span><span class="oname">${esc(o.name)}${o.required ? " (obligatoria)" : ""}</span><br/>
          <span class="odesc">${esc(o.description || "")}</span></span>
        </label>`;
      }).join("");
      if (!opts) return;
      div.innerHTML = `<h3>${esc(g.name)}</h3><p class="hint">${esc(fzKindHint(g.kind))}</p>${opts}`;
      body.append(div);
      div.querySelectorAll("input").forEach((inp) => {
        inp.addEventListener("change", () => {
          const gg = +inp.dataset.g, oo = +inp.dataset.o;
          if (g.kind === "any") {
            const cur = new Set(FZ.selections[gg] || []);
            inp.checked ? cur.add(oo) : cur.delete(oo);
            if (cur.size) FZ.selections[gg] = [...cur].sort((a, b) => a - b);
            else delete FZ.selections[gg];
          } else {
            FZ.selections[gg] = [oo];
          }
          fzSyncPrune();
          renderFzStep();
        });
      });
      // Imágenes perezosas del paso.
      div.querySelectorAll(".fz-opt").forEach((row) => {
        const inp = row.querySelector("input");
        const opt = g.options[+inp.dataset.o];
        if (opt.image) loadFzImage(row.querySelector("img"), FZ.prep.staging_id, opt.image);
      });
    });
  } else {
    // Resumen + metadatos editables (solo selecciones visibles/conservadas).
    const kept = fzEvaluate(FZ.selections).kept;
    const chosen = [];
    fzFlatGroups().forEach(({ g }, gid) => {
      (kept[gid] || []).forEach((oi) => {
        if (g.options[oi]) chosen.push(`${g.name}: ${g.options[oi].name}`);
      });
    });
    const s = FZ.prep.suggest;
    const div = document.createElement("div");
    div.innerHTML = `<div class="fz-summary">
        <b>${chosen.length} opciones elegidas</b>
        <p class="hint">${chosen.map(esc).join("<br/>") || "Solo archivos requeridos."}</p>
      </div>
      <div class="fz-meta">
        <label>ID <input id="fz-id" type="text" value="${esc(s.id)}" /></label>
        <label>Nombre <input id="fz-name" type="text" value="${esc(s.name)}" /></label>
        <label>Versión <input id="fz-version" type="text" value="${esc(s.version)}" /></label>
      </div>`;
    body.append(div);
  }
  const hasPrev = last ? visList.length > 0 : visList.some((i) => i < FZ.stepIdx);
  $("fz-back").disabled = !hasPrev;
  $("fz-next").hidden = last;
  $("fz-install").hidden = !last;
}

function fzValidateStep() {
  const ev = fzEvaluate(FZ.selections);
  const step = FZ.prep.fomod.steps[FZ.stepIdx];
  for (let gi = 0; gi < step.groups.length; gi++) {
    const g = step.groups[gi];
    if (!visMatches(g.visible, ev.flags)) continue;
    const gid = fzGid(FZ.stepIdx, gi);
    const n = (FZ.selections[gid] || []).length;
    if (g.kind === "exactly_one" && n !== 1) {
      const err = $("fz-error");
      err.textContent = `El grupo "${g.name}" exige exactamente una opción.`;
      err.hidden = false;
      return false;
    }
  }
  return true;
}

function fzStepNext() {
  const visList = fzVisibleList();
  const nxt = visList.find((i) => i > FZ.stepIdx);
  FZ.stepIdx = nxt === undefined ? FZ.prep.fomod.steps.length : nxt;
}

function fzStepPrev() {
  const visList = fzVisibleList();
  const prevs = visList.filter((i) => i < FZ.stepIdx);
  if (prevs.length) FZ.stepIdx = prevs[prevs.length - 1];
}

$("fz-back").addEventListener("click", () => {
  if (!FZ) return;
  fzStepPrev();
  renderFzStep();
});

$("fz-next").addEventListener("click", () => {
  if (!FZ || !fzValidateStep()) return;
  fzStepNext();
  renderFzStep();
});

$("fz-cancel").addEventListener("click", () => { cancelFz(); });

$("fz-install").addEventListener("click", async () => {
  if (!FZ) return;
  const modId = $("fz-id").value.trim();
  const name = $("fz-name").value.trim() || modId;
  const version = $("fz-version").value.trim() || "1.0";
  if (!modId) {
    const err = $("fz-error");
    err.textContent = "Indica un ID para el mod.";
    err.hidden = false;
    return;
  }
  await withBusy("Agregando mod…", async () => {
    if (!(await checkDuplicate(modId))) {
      return;
    }
    const sid = FZ.prep.staging_id;
    const selections = FZ.selections;
    FZ = null;
    $("fomod-dialog").close();
    setStatus("Instalando selección… (puede tardar)");
    try {
      const r = await call("finish_fomod_ingest", {
        stagingId: sid, modId: await uniqueId(modId), name, version, selections,
      });
      const plug = r.plugins.length ? ` Plugins: ${r.plugins.join(", ")}.` : " Sin plugins.";
      let extra = "";
      if (r.pruned_hidden) extra += ` ${r.pruned_hidden} opciones ocultas podadas.`;
      if (r.skipped_unsupported_conditionals) extra += ` ${r.skipped_unsupported_conditionals} condicionales no soportados omitidos.`;
      if (r.skipped_missing_sources) extra += ` ${r.skipped_missing_sources} fuentes ausentes omitidas.`;
      await call("set_active", { id: r.meta.id, active: true });
      setStatus(`Mod ${r.meta.id} instalado (${r.files_copied} ops).${plug}${extra}`, "ok");
    } catch {
      await call("cancel_ingest", { stagingId: sid }).catch(() => {});
    }
    try {
      const s = await invoke("sync_plugins_cmd");
      setStatus(statusEl.textContent + ` ✓ ${s.count} plugins sincronizados.`, "ok");
    } catch (e) {
      setStatus(statusEl.textContent + ` ⚠ plugins.txt no sincronizado: ${e}`, "warn");
    }
    await refresh(false);
  });
});

// ---------- acciones reutilizables (barra y menú) ----------

async function doSync() {
  try {
    const r = await call("sync_plugins_cmd");
    setStatus(`✓ ${r.count} plugins -> ${shortPath(r.path, 70)}`, "ok");
  } catch { /* ya mostrado */ }
}

async function doMount() {
  const ok = await confirmDialog({
    title: "Montar overlay",
    body: "Se montará el overlay de producción sobre el Data del juego.\nEl Data original se aparta y se restaura al desmontar.\nNo actualices el juego mientras esté montado.",
    ok: "Montar",
  });
  if (ok !== "ok") return;
  try {
    const msg = await call("mount_game");
    setStatus(msg, "ok");
    await refresh(false);
  } catch { /* ya mostrado */ }
}

async function doUnmount() {
  try {
    await call("unmount_overlay");
    setStatus("Desmontado.", "ok");
    await refresh(false);
  } catch { /* ya mostrado */ }
}

$("btn-overlay").addEventListener("click", async () => {
  const o = lastOverview || (await call("get_overview"));
  if (o.mounted || o.needs_recovery) await doUnmount();
  else await doMount();
});

$("btn-sync").addEventListener("click", doSync);

/// Lanzamiento con guardia (montaje + sync). `viaOverride` lo fuerzan los
/// elementos de menú; el botón usa el select.
async function doLaunch(viaOverride) {
  const via = viaOverride || $("launch-via").value;
  const o = lastOverview || (await call("get_overview"));
  if (via === "skse" && !o.skse_installed) {
    setStatus(`SKSE no instalado: coloca ${o.skse_loader || "el loader"} en la carpeta del juego.`, "warn");
    return;
  }
  // Sin mods activos (p. ej. primer arranque) se lanza sin montar ni tocar
  // plugins.txt: el juego debe generar lo suyo en el Data real.
  const hasMods = lastMods.some((m) => m.active);
  let st = null;
  try {
    st = await invoke("sync_status");
  } catch (e) {
    setStatus(`No se pudo comprobar sync: ${e}`, "warn");
  }
  const missing = [];
  let needsRemount = false;
  if (hasMods) {
    needsRemount = o.mounted && o.mount_stale;
    if (needsRemount) missing.push("remontar el overlay para aplicar los cambios");
    else if (!o.mounted) missing.push("montar el overlay");
    if (st && !st.synced) missing.push(`sincronizar plugins (${st.detail})`);
  }
  if (missing.length) {
    const choice = await confirmDialog({
      title: "Preparar lanzamiento",
      body: `Antes de lanzar falta:\n• ${missing.join("\n• ")}\n\n¿Aplicar ahora y luego lanzar?`,
      ok: needsRemount ? "Remontar y lanzar" : "Aplicar y lanzar",
      alt: "Lanzar tal cual",
      cancel: "Cancelar",
    });
    if (choice === null) {
      setStatus("Lanzamiento cancelado.", "");
      return;
    }
    if (choice === "ok") {
      try {
        if (needsRemount) {
          await call("unmount_overlay");
          await call("mount_game");
          await refresh(false);
        } else if (!o.mounted) {
          await call("mount_game");
          await refresh(false);
        }
        try {
          const r = await call("sync_plugins_cmd");
          setStatus(`✓ ${r.count} plugins sincronizados.`, "ok");
        } catch (e) {
          setStatus(`⚠ plugins.txt no sincronizado: ${e}`, "warn");
        }
      } catch {
        setStatus("No se pudo preparar el lanzamiento (ver estado).", "err");
        await refresh(false);
        return;
      }
    }
  }
  try {
    await call("launch_game", { via });
    watchLaunch(via); // indicador: espera a que aparezca el proceso
  } catch { /* ya mostrado */ }
}

/// Nombre visible del juego actual.
function gameLabel() {
  const g = (lastOverview?.games || []).find((x) => x.id === lastOverview?.game_id);
  return g ? g.name : (lastOverview?.game_id || "el juego");
}

// Vigila el arranque: deshabilita el botón, muestra "Iniciando…", espera a
// que aparezca el proceso (hasta 3 min) y, si es SKSE, comprueba su log.
let launchWatchId = 0;
async function watchLaunch(via) {
  const btn = $("btn-launch");
  const label = gameLabel();
  const mine = ++launchWatchId;
  const original = "▶ Lanzar juego";
  btn.disabled = true;
  btn.textContent = "⏳ Iniciando…";
  setStatus(`Iniciando ${label}… (SteamVR/Proton pueden tardar; espera hasta 3 min)`, "");
  const start = Date.now();
  const timeoutMs = 180000;
  let running = false;
  while (mine === launchWatchId && Date.now() - start < timeoutMs) {
    await new Promise((r) => setTimeout(r, 2000));
    try {
      running = await invoke("is_game_running");
    } catch {
      running = false;
    }
    if (running) break;
  }
  if (mine !== launchWatchId) return; // otro lanzamiento posterior
  btn.disabled = false;
  btn.textContent = original;
  if (!running) {
    setStatus(`${label} no parece haber arrancado en 3 min (revisa los logs de SKSE/Proton).`, "warn");
    return;
  }
  if (via === "skse") {
    try {
      const st = await invoke("skse_log_status");
      if (st && st.loaded) {
        setStatus(`${label} en ejecución · SKSE cargado.`, "ok");
      } else {
        setStatus(
          `${label} en ejecución, pero SKSE no consta como cargado (log: ${st?.path || "no encontrado"}).`,
          "warn"
        );
      }
    } catch {
      setStatus(`${label} en ejecución.`, "ok");
    }
  } else {
    setStatus(`${label} en ejecución.`, "ok");
  }
}

$("btn-launch").addEventListener("click", () => doLaunch());

$("launch-via").addEventListener("change", async (e) => {
  await call("set_launch_via", { via: e.target.value }, `Lanzamiento: ${e.target.value}.`);
  await refresh(false);
});

// ---------- menú superior ----------

function closeMenus() {
  document.querySelectorAll("#menubar .menu.open").forEach((m) => m.classList.remove("open"));
}
document.querySelectorAll("#menubar .menu-btn").forEach((btn) =>
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    const menu = btn.closest(".menu");
    const wasOpen = menu.classList.contains("open");
    closeMenus();
    if (!wasOpen) menu.classList.add("open");
  })
);
document.addEventListener("click", () => closeMenus());
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenus();
});
// Cualquier acción del menú se cierra al pulsarla.
document
  .querySelectorAll("#menubar .menu-pop .menu-item:not(.has-sub), #menubar .menu-sub .menu-item")
  .forEach((it) => it.addEventListener("click", () => closeMenus()));
// El ítem con submenú no ejecuta nada: no debe cerrar el menú al pulsarlo.
document.querySelectorAll("#menubar .menu-item.has-sub").forEach((it) =>
  it.addEventListener("click", (e) => e.stopPropagation())
);

$("mi-add-mod").addEventListener("click", () => pickAndAddMod());
$("mi-rescan").addEventListener("click", async () => {
  await refresh();
  setStatus("Re-escaneado.", "ok");
});
$("mi-sync").addEventListener("click", doSync);
$("mi-mount").addEventListener("click", async () => {
  const o = lastOverview || (await call("get_overview"));
  if (o.mounted) {
    setStatus("Ya está montado. Desmóntalo primero para remontar.", "warn");
    return;
  }
  await doMount();
});
$("mi-unmount").addEventListener("click", doUnmount);
$("mi-launch-skse").addEventListener("click", () => doLaunch("skse"));
$("mi-launch-steam").addEventListener("click", () => doLaunch("steam"));
$("mi-quit").addEventListener("click", () => window.__TAURI__.window.getCurrentWindow().close());
$("mi-about").addEventListener("click", async () => {
  const o = await call("get_overview");
  $("about-version").textContent =
    `Juego: ${o.game_id} · Perfil: ${o.profile} · Raíz: ${o.mods_root}`;
  $("about-dialog").showModal();
});
$("btn-close-about").addEventListener("click", () => $("about-dialog").close());

document.querySelectorAll("[data-open-dir]").forEach((b) =>
  b.addEventListener("click", async () => {
    const kind = b.dataset.openDir;
    try {
      const dir = kind === "logs" ? await call("open_logs_dir") : await call("open_app_dir", { kind });
      setStatus(`Abierto: ${dir}`, "ok");
    } catch { /* ya mostrado */ }
  })
);

document.querySelectorAll("[data-toggle-panel]").forEach((b) =>
  b.addEventListener("click", () => {
    const p = $(b.dataset.togglePanel);
    if (p) p.open = !p.open;
  })
);

refresh().catch((e) => setStatus(`Arranque: ${e}`, "err"));
loadVcredist();

// ---------- diagnóstico: plugins, conflictos, overwrite ----------

function fmtSize(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1048576) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1048576).toFixed(1)} MB`;
}

async function loadPlugins() {
  try {
    renderPlugins(await call("masters_status"));
  } catch { /* ya mostrado */ }
}

let lastPlugins = null;
let pluginSearchTerm = "";
let lastVcredist = null;

function pluginMatchesSearch(p) {
  if (!pluginSearchTerm) return true;
  return (
    p.name.toLowerCase().includes(pluginSearchTerm) ||
    (p.mod_id || "").toLowerCase().includes(pluginSearchTerm)
  );
}

function renderPlugins(st) {
  lastPlugins = st;
  const enabled = st.plugins.filter((p) => p.enabled).length;
  $("plugins-count").textContent = `${enabled}/${st.plugins.length} (${st.full_count}/${st.full_limit})`;
  // Switch maestro tri-estado (igual que Mods).
  const master = $("plugins-master");
  master.disabled = false; // ya hay estado real: deja de estar "cargando"
  master.setAttribute(
    "aria-checked",
    st.plugins.length > 0 && enabled === st.plugins.length ? "true" : "false"
  );
  master.classList.toggle("indeterminate", enabled > 0 && enabled < st.plugins.length);
  const warns = [];
  if (st.over_limit) warns.push(`Demasiados plugins completos: ${st.full_count}/${st.full_limit} (el juego puede no arrancar).`);
  if (st.base_unknown) warns.push("Juego base no detectado: los masters del juego no se pudieron comprobar.");
  const missing = st.plugins.filter((p) => p.enabled && p.missing.length);
  if (missing.length) warns.push(`${missing.length} plugin(s) con masters faltantes (marcados abajo).`);
  const viol = st.order_violations || [];
  if (viol.length) {
    const ej = viol.slice(0, 3).map((v) => `${esc(v.plugin)} ← ${esc(v.master)}`).join(", ");
    warns.push(
      `${viol.length} plugin(s) con un master cargando DESPUÉS (riesgo de CTD): ${ej}` +
      `${viol.length > 3 ? "…" : ""} <button id="btn-fix-order" class="ghost">Ordenar automáticamente</button>`
    );
  }
  if (st.esl_unsupported) {
    warns.push(
      "Hay plugins <code>.esl</code> que <b>no cargarán</b> en Skyrim VR sin el mod " +
      "“Skyrim VR ESL Support” (SKSEVR). Los <code>.esm</code>/<code>.esp</code> funcionan con normalidad."
    );
  }
  const vcr = lastVcredist;
  if (vcr && vcr.needed.length && !vcr.installed) {
    const mods = [...new Set(vcr.needed.map((n) => n.mod_id))].join(", ");
    warns.push(
      `${vcr.needed.length} plugin(s) SKSE necesitan el runtime VC++ (no instalado en el prefix): ${esc(mods)} ` +
      `<button id="btn-vcredist" class="ghost"${vcr.protontricks ? "" : " disabled"}>Instalar VC++</button>`
    );
  }
  $("plugins-warnings").innerHTML = warns
    .map((w) => `<div class="warnbox">${w}</div>`)
    .join("");
  const fixBtn = $("btn-fix-order");
  if (fixBtn) fixBtn.addEventListener("click", sortMastersFirst);
  const vcrBtn = $("btn-vcredist");
  if (vcrBtn) vcrBtn.addEventListener("click", installVcredistFlow);

  // Posición de carga (1-based) para los habilitados; los apagados no cargan.
  const loadPos = new Map();
  let p0 = 0;
  st.plugins.forEach((p) => { if (p.enabled) loadPos.set(p.name, ++p0); });
  const list = st.plugins.filter(pluginMatchesSearch);
  const rows = list
    .map((p) => {
      const n = loadPos.get(p.name) || 0;
      return `<tr draggable="true" data-plug-row="${esc(p.name)}">
      <td class="pos" title="${p.enabled ? `Carga ${n}º` : "Apagado"}">${p.enabled ? n : "—"}</td>
      <td class="handle" title="Arrastrar para reordenar">⠿</td>
      <td><button class="switch" role="switch" aria-checked="${p.enabled}" data-plug="${esc(p.name)}" title="${p.enabled ? "Apagar" : "Encender"}"></button></td>
      <td class="mono">${esc(p.name)}</td>
      <td><code>${esc(p.mod_id || "—")}</code></td>
      <td class="ver">${esc(p.kind || "—")}</td>
      <td class="ver" title="${esc(p.masters.join(", "))}">${esc(p.masters.slice(0, 2).join(", "))}${p.masters.length > 2 ? "…" : ""}</td>
      <td>${p.missing.length ? `<span class="pill no">falta: ${esc(p.missing.join(", "))}</span>` : ""}</td>
    </tr>`;
    })
    .join("");
  const empty = pluginSearchTerm && !list.length
    ? '<tr><td colspan="8" class="hint">Sin resultados para la búsqueda.</td></tr>'
    : "";
  $("plugins-root").innerHTML = `<table><thead><tr>
      <th title="Orden de carga">N.º</th><th></th><th></th><th>Plugin</th><th>Mod</th><th>Tipo</th><th>Masters</th><th></th>
    </tr></thead><tbody>${rows}${empty}</tbody></table>`;
  const root = $("plugins-root");
  root.querySelectorAll("[data-plug]").forEach((sw) =>
    sw.addEventListener("click", async () => {
      const on = sw.getAttribute("aria-checked") !== "true";
      await mutate(on ? "Plugin encendido" : "Plugin apagado", () =>
        call("set_plugin_enabled", { plugin: sw.dataset.plug, enabled: on }));
      await loadPlugins();
    })
  );
  wirePluginDrag(root);
}

/// Arrastrar filas de plugins para reordenar el orden de carga.
function wirePluginDrag(root) {
  const rows = [...root.querySelectorAll("tbody tr[data-plug-row]")];
  let dragName = null;
  rows.forEach((r) => {
    r.addEventListener("dragstart", (e) => {
      if (e.target.closest("button,input")) { e.preventDefault(); return; }
      dragName = r.dataset.plugRow;
      r.classList.add("dragging");
      e.dataTransfer.setData("text/plain", dragName);
      e.dataTransfer.effectAllowed = "move";
    });
    r.addEventListener("dragend", () => {
      dragName = null;
      r.classList.remove("dragging");
      root.querySelectorAll(".dragover").forEach((x) => x.classList.remove("dragover"));
    });
    r.addEventListener("dragover", (e) => {
      if (!dragName) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "move";
      r.classList.add("dragover");
    });
    r.addEventListener("dragleave", () => r.classList.remove("dragover"));
    r.addEventListener("drop", async (e) => {
      e.preventDefault();
      e.stopPropagation();
      r.classList.remove("dragover");
      const target = r.dataset.plugRow;
      const from = dragName;
      dragName = null;
      if (!from || from === target) return;
      // Orden completo (incluye apagados) partiendo de la lista real.
      const names = lastPlugins.plugins.map((p) => p.name);
      const fi = names.indexOf(from);
      if (fi < 0) return;
      names.splice(fi, 1);
      let ti = names.indexOf(target);
      if (ti < 0) return;
      const rect = r.getBoundingClientRect();
      if (e.clientY > rect.top + rect.height / 2) ti += 1;
      names.splice(Math.min(ti, names.length), 0, from);
      await setPluginOrder(names, "Orden de plugins guardado");
    });
  });
}

/// Guarda el orden y sincroniza `plugins.txt`.
async function setPluginOrder(names, label) {
  try {
    await call("set_plugin_order", { plugins: names });
  } catch {
    await refresh(false);
    return;
  }
  try {
    const r = await call("sync_plugins_cmd");
    setStatus(`${label}. ✓ ${r.count} plugins sincronizados.`, "ok");
  } catch (e) {
    setStatus(`${label}. ⚠ plugins.txt no sincronizado: ${e}`, "warn");
  }
  await loadPlugins();
}

/// Auto-orden: masters antes que sus dependientes (fija los oficiales arriba).
async function sortMastersFirst() {
  try {
    const n = await call("sort_plugins_masters_first");
    setStatus(`Ordenados ${n} plugins (masters primero).`, "ok");
  } catch {
    await refresh(false);
    return;
  }
  try {
    const r = await call("sync_plugins_cmd");
    setStatus(statusEl.textContent + ` ✓ ${r.count} plugins sincronizados.`, "ok");
  } catch (e) {
    setStatus(statusEl.textContent + ` ⚠ plugins.txt no sincronizado: ${e}`, "warn");
  }
  await loadPlugins();
}

$("btn-sort-masters").addEventListener("click", sortMastersFirst);

// ---------- runtime VC++ (prefix Proton) ----------

async function loadVcredist() {
  try {
    lastVcredist = await call("vcredist_status");
  } catch {
    lastVcredist = null;
  }
  renderVcredistBanner();
  // Re-render del panel de Plugins con el nuevo aviso (sin re-escanear).
  if (lastPlugins && $("plugins-panel").open) renderPlugins(lastPlugins);
}

function renderVcredistBanner() {
  const b = $("vcredist-banner");
  const v = lastVcredist;
  const needs = v && v.needed && v.needed.length && !v.installed;
  if (!needs) {
    b.hidden = true;
    b.innerHTML = "";
    return;
  }
  const mods = [...new Set(v.needed.map((n) => n.mod_id))].join(", ");
  b.innerHTML = `⚠ ${v.needed.length} plugin(s) SKSE necesitan el runtime VC++ y no está instalado en el prefix. ` +
    `Mods: <code>${esc(mods)}</code>${v.protontricks ? "" : " (protontricks no disponible)"} `;
  const btn = document.createElement("button");
  btn.textContent = "Instalar VC++ (protontricks)";
  btn.disabled = !v.protontricks;
  btn.addEventListener("click", installVcredistFlow);
  b.append(btn);
  b.hidden = false;
}

async function installVcredistFlow() {
  const v = lastVcredist || {};
  if (v.steam_running) {
    setStatus("Cierra Steam antes de instalar el VC++ (protontricks modifica el prefix).", "warn");
    return;
  }
  if (!v.protontricks) {
    setStatus("protontricks no está instalado.", "err");
    return;
  }
  const ok = await confirmDialog({
    title: "Instalar VC++ (protontricks)",
    body:
      "Se instalará el runtime Visual C++ 2015-2022 en el prefix de Proton del juego con protontricks.\n\n" +
      "Requiere Steam cerrado y puede tardar varios minutos.",
    ok: "Instalar",
  });
  if (ok !== "ok") return;
  await withBusy("Instalando VC++ en el prefix… (puede tardar)", async () => {
    try {
      await call("install_vcredist");
      setStatus("VC++ instalado. Relanza el juego para probarlo.", "ok");
    } catch { /* ya mostrado */ }
    await loadVcredist();
  });
}

// Switch maestro de Plugins: enciende/apaga todos (sin plegar el panel).
$("plugins-master").addEventListener("click", async (e) => {
  e.preventDefault();
  e.stopPropagation();
  if (!lastPlugins || !lastPlugins.plugins.length) return;
  const allOn = lastPlugins.plugins.every((p) => p.enabled);
  await mutate(allOn ? "Todos los plugins apagados" : "Todos los plugins encendidos", () =>
    call("set_all_plugins_enabled", { enabled: !allOn }));
  await loadPlugins();
});

$("plugins-search").addEventListener("input", (e) => {
  pluginSearchTerm = e.target.value.trim().toLowerCase();
  if (lastPlugins) renderPlugins(lastPlugins);
});

$("plugins-panel").addEventListener("toggle", (e) => {
  if (e.target.open) {
    loadPlugins();
    loadVcredist();
  }
});

let conflictsCache = [];
$("btn-conflicts").addEventListener("click", async () => {
  setStatus("Escaneando conflictos… (puede tardar)");
  try {
    const r = await call("scan_conflicts");
    conflictsCache = r.conflicts;
    $("conflicts-sub").textContent = `${r.conflicts.length} archivo(s) en conflicto. El último de la lista gana.`;
    renderConflicts("");
    $("conflicts-dialog").showModal();
    setStatus("Listo.", "");
  } catch { /* ya mostrado */ }
});

function renderConflicts(f) {
  const t = f.toLowerCase();
  const list = conflictsCache
    .filter((c) => !t || c.path.includes(t) || c.winner.toLowerCase().includes(t)
      || c.providers.some((p) => p.toLowerCase().includes(t)))
    .slice(0, 500);
  $("conflicts-body").innerHTML = list.map((c) => `<div class="conf-row"><code>${esc(c.path)}</code><br/>gana <span class="conf-winner">${esc(c.winner)}</span> <span class="conf-losers">(${c.providers.map(esc).join(" → ")})</span></div>`).join("")
    || '<p class="hint">Sin resultados.</p>';
  if (conflictsCache.length > 500 && !t) {
    $("conflicts-body").innerHTML += '<p class="hint">Mostrando 500 (usa el filtro).</p>';
  }
}

$("conflicts-filter").addEventListener("input", (e) => renderConflicts(e.target.value.trim()));
$("btn-close-conflicts").addEventListener("click", () => $("conflicts-dialog").close());

$("btn-overwrite").addEventListener("click", async () => {
  try {
    renderOverwrite(await call("list_overwrite"));
    $("overwrite-dialog").showModal();
  } catch { /* ya mostrado */ }
});

function renderOverwrite(files) {
  $("overwrite-body").innerHTML = files.map((f) => `<label class="ov-row">
      <input type="checkbox" data-ov="${esc(f.path)}" checked />
      <code title="${esc(f.path)}">${esc(f.path)}</code>
      <span class="ov-size">${fmtSize(f.size)}</span>
    </label>`).join("") || '<p class="hint">Vacío: nada generado todavía.</p>';
}

$("btn-promote").addEventListener("click", async () => {
  const paths = [...document.querySelectorAll("[data-ov]:checked")].map((c) => c.dataset.ov);
  const modId = $("promote-id").value.trim();
  const name = $("promote-name").value.trim() || modId;
  if (!paths.length || !modId) {
    setStatus("Marca archivos e indica un ID.", "err");
    return;
  }
  try {
    const m = await call("promote_overwrite", { paths, modId, name });
    await call("set_active", { id: m.id, active: true });
    setStatus(`Mod ${m.id} creado desde overwrite y activado.`, "ok");
    $("overwrite-dialog").close();
    $("promote-id").value = "";
    $("promote-name").value = "";
  } catch { /* ya mostrado */ }
  await refresh(false);
});

$("btn-close-overwrite").addEventListener("click", () => $("overwrite-dialog").close());
