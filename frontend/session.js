// The startup URL delivers its one-time ticket in the fragment.
const url = new URL(window.location.href);
const ticket = new URLSearchParams(url.hash.slice(1)).get("ticket");
history.replaceState(null, "", url.pathname);
const message = document.getElementById("session-status");

if (ticket) {
  try {
    const result = await fetch("/api/session/exchange", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ticket }),
      cache: "no-store",
    });
    if (!result.ok) throw new Error("session exchange failed");
    window.location.replace("/");
  } catch {
    message.textContent = "启动链接已失效。请重新启动 ATELIER 获取新的链接。";
  }
} else {
  message.textContent = "请使用 ATELIER 提供的本地启动链接。";
}
