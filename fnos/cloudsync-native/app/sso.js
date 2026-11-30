const launch = document.getElementById("launch");
const statusText = document.getElementById("status");
const gateway = new URL("/app/cloudsync-native/", location.origin);
gateway.port = "5666";
launch.href = gateway.href;

const ticket = location.hash.slice(1);
if (ticket) {
  history.replaceState(null, "", "/fnos-sso");
}
if (/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
  statusText.textContent = "正在使用飞牛会话登录…";
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 15000);
  fetch("/fnos-sso/consume", {
    method: "POST",
    body: ticket,
    credentials: "same-origin",
    cache: "no-store",
    signal: controller.signal,
  }).then((response) => {
    if (response.status !== 204) {
      throw new Error("Invalid session");
    }
    location.replace("/?launchApp=SYNO.SDS.DSCloudSync.Instance");
  }).catch(() => {
    statusText.textContent = "会话登录未完成，请从飞牛应用图标重新打开。";
  }).finally(() => clearTimeout(timeout));
} else {
  statusText.textContent = "请从飞牛应用图标打开 Cloud Sync。";
}
