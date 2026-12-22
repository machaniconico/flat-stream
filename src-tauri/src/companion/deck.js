(() => {
  "use strict";
  const byId = id => document.getElementById(id);
  const main = document.querySelector("main");
  const dialog = document.querySelector("dialog");
  const cache = new Map();
  let token, timer, pending, confirmation;
  let generation = 0;
  let connected = false;
  let polling;
  let refresh = false;
  let delay = 1000;

  function element(tag, text) {
    const node = document.createElement(tag);
    node.textContent = text;
    return node;
  }

  function button(name, action, pressed) {
    const node = element("button", name);
    if (pressed !== undefined) node.setAttribute("aria-pressed", String(pressed));
    node.onclick = () => send(action, node);
    return node;
  }

  function controls() {
    for (const node of main.querySelectorAll("button")) {
      node.disabled = !connected || !!pending || node.hasAttribute("data-unavailable");
    }
  }

  // Keep focus and scroll stable while the elapsed counters tick.
  function list(id, data, build) {
    const key = JSON.stringify(data);
    if (cache.get(id) === key) return;
    const nodes = build();
    byId(id).replaceChildren(...(nodes.length ? nodes : [element("p", "項目がありません")]));
    cache.set(id, key);
  }

  function meter(id, name, stats) {
    const panel = byId(id);
    panel.classList.toggle("live", stats.live);
    panel.querySelector("strong").textContent = name + (stats.paused ? " 一時停止" : stats.live ? "中" : " 停止中");
    const seconds = Math.floor(stats.elapsedMs / 1000);
    panel.querySelector("time").textContent = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
      .map(n => String(n).padStart(2, "0")).join(":");
    panel.querySelector("small").textContent = "ドロップ " + stats.droppedFrames + " (" + stats.dropRatePercent.toFixed(1) + "%)";
  }

  function render(state) {
    const { recording, streaming } = state.output;
    meter("recording", "録画", recording);
    meter("streaming", "配信", streaming);
    byId("limit").textContent = state.truncated ? "一部の項目を省略しています" : "";
    list("slides", state.slides, () => state.slides.items.map(slide => {
      const active = state.slides.activeId === slide.id;
      const node = button(slide.name, { type: "select_slide", slideId: slide.id }, active);
      if (active) node.prepend(element("small", "選択中"));
      return node;
    }));
    list("audio", state.audio, () => state.audio.map(source => {
      const node = button("", { type: "set_audio_muted", sourceId: source.id, muted: !source.muted }, source.muted);
      node.className = "row";
      node.append(element("span", source.name), element("small", source.muted ? "ミュート中" : "音声オン"));
      return node;
    }));
    list("sounds", state.soundboard, () => state.soundboard.map(pad =>
      button(pad.name, { type: "play_sound", padId: pad.id })));
    list("chat", state.chat, () => state.chat.map(comment => {
      const row = document.createElement("article");
      row.append(element("strong", comment.author), element("div", comment.message),
        button(comment.pinned ? "ピンを外す" : "ピン留め", {
          type: "pin_comment", commentId: comment.id, pinned: !comment.pinned,
        }, comment.pinned));
      return row;
    }));
    list("output", [state.permissions, recording.live, streaming.live, streaming.startable], () => {
      if (dialog.open) dialog.close();
      if (!state.permissions.outputControl) return [element("p", "PC の設定で許可すると使えます")];
      return ["recording", "streaming"].map(id => {
        const stats = state.output[id];
        const label = (id === "recording" ? "録画" : "配信") + (stats.live ? "を停止" : "を開始");
        const node = element("button", label);
        if (!stats.live && stats.startable === false) {
          node.dataset.unavailable = "";
          node.textContent += "（未設定）";
        }
        node.onclick = () => {
          if (pending || !connected) return;
          confirmation = { node, action: { type: (stats.live ? "stop_" : "start_") + id, confirm: true } };
          byId("question").textContent = label + "しますか？";
          byId("confirm").textContent = label;
          dialog.showModal();
          byId("cancel").focus();
        };
        return node;
      });
    });
    main.hidden = false;
  }

  byId("marker").onclick = () => send({ type: "add_marker" }, byId("marker"));
  byId("cancel").onclick = () => dialog.close();
  dialog.onclose = () => { confirmation = null; };
  byId("confirm").onclick = () => {
    if (!dialog.open || !confirmation) return;
    const { action, node } = confirmation;
    dialog.close();
    send(action, node);
  };

  function disconnect() {
    connected = false;
    if (dialog.open) dialog.close();
    byId("connection").textContent = "未接続";
    byId("failure").textContent = token ? "接続が切れました" : "PC の QR コードをもう一度読み取ってください";
    controls();
  }

  function reset(next) {
    generation++;
    polling?.abort();
    token = next;
    clearTimeout(timer);
    pending = null;
    refresh = false;
    delay = 1000;
    main.hidden = true;
    byId("result").textContent = "";
    disconnect();
    if (token) {
      byId("failure").textContent = "";
      byId("connection").textContent = "接続中";
      poll();
    }
  }

  async function send(action, node) {
    if (!connected || pending || !token) return;
    const current = generation;
    pending = node;
    controls();
    byId("result").textContent = "送信中";
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 30000);
    try {
      const response = await fetch("/api/action", {
        method: "POST", signal: controller.signal, headers: { "Content-Type": "application/json", "X-Deck-Token": token },
        body: JSON.stringify(action), redirect: "error",
      });
      if (current !== generation) return;
      if (response.status === 401) return reset();
      byId("result").textContent = response.ok ? "操作しました" : "操作できませんでした";
    } catch {
      if (current !== generation) return;
      disconnect();
      byId("result").textContent = "操作結果を確認できません";
    } finally {
      clearTimeout(timeout);
      if (current === generation) {
        pending = null;
        controls();
        poll();
      }
    }
  }

  async function poll() {
    clearTimeout(timer);
    if (document.hidden || !token) return;
    if (polling) { refresh = true; return; }
    polling = new AbortController();
    const timeout = setTimeout(() => polling.abort(), 6000);
    const current = generation;
    let wait = 1000;
    try {
      const response = await fetch("/api/state", { signal: polling.signal, headers: { "X-Deck-Token": token }, redirect: "error" });
      if (current !== generation) return;
      if (response.status === 401) return reset();
      if (!response.ok) throw Error();
      const state = await response.json();
      if (current !== generation || pending) return;
      render(state);
      delay = 1000;
      connected = true;
      byId("connection").textContent = "接続中";
      byId("failure").textContent = "";
      controls();
    } catch {
      if (current !== generation) return;
      disconnect();
      wait = delay;
      delay = Math.min(5000, 2 * delay);
    } finally {
      clearTimeout(timeout);
      polling = null;
      if (refresh) { refresh = false; poll(); }
      else if (token && !document.hidden) timer = setTimeout(poll, wait);
    }
  }

  function readFragment() {
    const match = /^#token=([A-Za-z0-9_-]{43})$/.exec(location.hash);
    history.replaceState(null, "", location.pathname);
    reset(match?.[1]);
  }
  window.addEventListener("hashchange", readFragment);
  document.addEventListener("visibilitychange", () => document.hidden ? clearTimeout(timer) : poll());
  readFragment();
})();
