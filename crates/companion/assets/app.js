"use strict";

for (const button of document.querySelectorAll("button[data-copy]")) {
  button.addEventListener("click", async () => {
    const target = document.querySelector(button.dataset.copy);
    const text = target.dataset.link ?? target.dataset.fingerprint;
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      const label = button.dataset.copy === "#pair-link" ? "Link copied" : "Fingerprint copied";
      button.querySelector("use").setAttribute("href", "#i-check");
      for (const attr of ["aria-label", "title", "data-tip"]) {
        button.setAttribute(attr, label);
      }
    } catch {
      const range = document.createRange();
      range.selectNodeContents(target);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
  });
}

const setupClock = document.querySelector("[data-setup-clock]");
if (setupClock) {
  countdown(setupClock, () => window.location.replace("/admin/"));
}

const pairLink = document.querySelector("#pair-link");
if (pairLink) {
  const knownDevices = new Set(pairLink.dataset.devices.split(" "));
  const clock = document.querySelector("[data-link-clock]");
  let expired = false;
  countdown(clock, () => {
    expired = true;
    pairLink.textContent = "";
    delete pairLink.dataset.link;
    document.querySelector(".linkbox").hidden = true;
    document.querySelector(".link-time").hidden = true;
    document.querySelector(".link-time form").remove();
    document.querySelector("#link-waiting").hidden = true;
    document.querySelector("#link-expired").hidden = false;
  });

  async function poll() {
    if (expired) return;
    try {
      const response = await fetch("/admin/status", { cache: "no-store", signal: AbortSignal.timeout(4000) });
      if (response.status === 401) {
        window.location.replace("/admin/");
        return;
      }
      if (response.ok) {
        const status = await response.json();
        if (status.recent_pairings.some((device) => !knownDevices.has(device.id))) {
          window.location.replace("/admin/");
          return;
        }
      }
    } catch {
      // Poll again while the link is live.
    }
    if (!expired) window.setTimeout(poll, 2000);
  }
  window.setTimeout(poll, 2000);
}

function countdown(element, onExpiry) {
  const end = performance.now() + Number(element.dataset.seconds) * 1000;
  const timer = window.setInterval(() => {
    const seconds = Math.max(0, Math.ceil((end - performance.now()) / 1000));
    const minutes = String(Math.floor(seconds / 60)).padStart(2, "0");
    element.textContent = `${minutes}:${String(seconds % 60).padStart(2, "0")}`;
    if (seconds === 0) {
      window.clearInterval(timer);
      onExpiry();
    }
  }, 250);
}
