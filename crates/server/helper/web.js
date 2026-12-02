"use strict";

const DEVICE_KEY = "_deviceId2";
const CREDENTIALS_KEY = "jellyfin_credentials";
const AUTO_LOGIN_KEY = "enableAutoLogin";
const MANUAL_CONNECTION = 2;
const LINK_PATH = "/link";
const FAILED_PAGE = "/link?done=web-failed";
const UNKNOWN_BROWSER = "Web Browser";
const BROWSERS = [
  ["Edg/", "Edge"],
  ["OPR/", "Opera"],
  ["Firefox/", "Firefox"],
  ["Chrome/", "Chrome"],
  ["Safari/", "Safari"],
];

function deviceId() {
  const stored = localStorage.getItem(DEVICE_KEY);
  if (stored) {
    return stored;
  }
  const created = btoa([navigator.userAgent, Date.now()].join("|")).replaceAll(
    "=",
    "1",
  );
  localStorage.setItem(DEVICE_KEY, created);
  return created;
}

function browserName() {
  const found = BROWSERS.find(([marker]) =>
    navigator.userAgent.includes(marker),
  );
  return found ? found[1] : UNKNOWN_BROWSER;
}

function serverAddress() {
  const path = location.pathname;
  return location.origin + path.slice(0, path.lastIndexOf(LINK_PATH));
}

function storedCredentials() {
  try {
    return JSON.parse(localStorage.getItem(CREDENTIALS_KEY) || "{}") || {};
  } catch {
    return {};
  }
}

function remember(login, address) {
  const stored = storedCredentials();
  const others = (stored.Servers || []).filter(
    (server) => server.Id !== login.ServerId,
  );
  stored.Servers = others.concat([
    {
      Id: login.ServerId,
      ManualAddress: address,
      LastConnectionMode: MANUAL_CONNECTION,
      AccessToken: login.AccessToken,
      UserId: login.UserId,
      DateLastAccessed: Date.now(),
    },
  ]);
  localStorage.setItem(CREDENTIALS_KEY, JSON.stringify(stored));
  localStorage.removeItem(AUTO_LOGIN_KEY);
}

async function logIn() {
  const page = document.getElementById("login");
  const address = serverAddress();
  const response = await fetch(address + LINK_PATH + "/web/token", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      csrf: page.dataset.csrf,
      deviceId: deviceId(),
      deviceName: browserName(),
    }),
    credentials: "same-origin",
    cache: "no-store",
  });
  if (!response.ok) {
    throw new Error("the server refused the login: " + response.status);
  }
  remember(await response.json(), address);
  location.replace(address + "/web/");
}

logIn().catch(() => location.replace(FAILED_PAGE));
