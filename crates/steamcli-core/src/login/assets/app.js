// steamcli login page: polls `status`, posts the password and Steam Guard code.
// Every URL is relative to the page, which lives under the secret path.
"use strict";

const $ = (id) => document.getElementById(id);
const POLL_MS = 1000;
let lastQr = null;
let qrVersion = 0;
let finished = false;

function show(id, visible) {
  $(id).hidden = !visible;
}

function setError(text) {
  $("error").textContent = text || "";
  show("error", Boolean(text));
}

function setBusy(busy) {
  for (const b of document.querySelectorAll("button")) b.disabled = busy;
}

function guardText(s) {
  if (s.email) {
    const where = s.hint ? ` sent to your ${s.hint} address` : " sent to your email";
    return `Enter the code${where}.`;
  }
  const approve = s.can_approve ? " You can also tap Approve in the Steam app." : "";
  return `Enter the code from the Steam Guard mobile authenticator.${approve}`;
}

function render(s) {
  const waiting = s.state === "waiting";
  show("login", waiting);
  show("guard", s.state === "need_code");
  show("done", s.state === "done");
  setBusy(s.state === "working");

  switch (s.state) {
    case "waiting":
      $("message").textContent = "";
      setError(s.error);
      if (s.qr_url && s.qr_url !== lastQr) {
        lastQr = s.qr_url;
        qrVersion += 1;
        $("qr").src = `qr.svg?v=${qrVersion}`;
      }
      show("qr", Boolean(s.qr_url));
      show("qr-missing", !s.qr_url);
      break;
    case "working":
      $("message").textContent = "Talking to Steam…";
      setError(null);
      break;
    case "need_code":
      $("message").textContent = "";
      $("guard-text").textContent = guardText(s);
      setError(s.error);
      break;
    case "approve":
      $("message").textContent = s.email
        ? "Click the confirmation link Steam emailed you."
        : "Tap Approve in the Steam mobile app.";
      setError(null);
      break;
    case "done":
      finished = true;
      $("message").textContent = "";
      $("done-text").textContent =
        `Signed in as ${s.account_name}. You can close this tab and go back to the terminal.`;
      setError(null);
      break;
    case "failed":
      finished = true;
      show("login", false);
      $("message").textContent = "";
      setError(`Login failed: ${s.error}. Run steamcli login again.`);
      break;
  }
}

async function poll() {
  if (finished) return;
  try {
    const resp = await fetch("status", { cache: "no-store" });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    render(await resp.json());
  } catch (e) {
    // steamcli exits after the login; once it's gone, stop polling.
    finished = true;
    setError("steamcli is no longer running. If the login didn't finish, run steamcli login again.");
  }
  if (!finished) setTimeout(poll, POLL_MS);
}

async function post(path, body) {
  setBusy(true);
  try {
    const resp = await fetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    if (!resp.ok) setError(await resp.text());
  } catch (e) {
    setError("steamcli is no longer running.");
  } finally {
    setBusy(false);
  }
}

$("password-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const password = $("password").value;
  $("password").value = "";
  post("password", { account: $("account").value, password });
});

$("code-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const code = $("code").value;
  $("code").value = "";
  post("code", { code });
});

poll();
