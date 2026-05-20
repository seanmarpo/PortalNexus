// ============================================================
// PortalNexus – Main application logic
// ============================================================

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// ---------------------
// State
// ---------------------
let sessions = [];
let selectedUserId = null; // the `sub` / user id of the selected session
let selectedCharacterId = null; // chosen character within the selected session

let config = {
  selected_user_id: null,
  close_after_launch: false,
  selected_characters: {},
};

// ---------------------
// DOM references (resolved once on DOMContentLoaded)
// ---------------------
let $accountsArea,
  $playBtn,
  $statusText,
  $settingsBtn,
  $settingsPanel,
  $closeAfterLaunch,
  $newsGrid,
  $newsArrowLeft,
  $newsArrowRight,
  $psaBanner,
  $psaText;

// News carousel state
let newsScrollIndex = 0;
let newsItemCount = 0;

// ============================================================
// Initialisation
// ============================================================
async function init() {
  // Grab DOM elements
  $accountsArea = document.getElementById("accounts-area");
  $playBtn = document.getElementById("play-btn");
  $statusText = document.getElementById("status-text");
  $settingsBtn = document.getElementById("settings-btn");
  $settingsPanel = document.getElementById("settings-panel");
  $closeAfterLaunch = document.getElementById("close-after-launch");

  $newsGrid = document.getElementById("news-grid");
  $newsArrowLeft = document.getElementById("news-arrow-left");
  $newsArrowRight = document.getElementById("news-arrow-right");
  $psaBanner = document.getElementById("psa-banner");
  $psaText = document.getElementById("psa-text");

  // --- Load persisted config ---
  try {
    config = await invoke("get_config");
    selectedUserId = config.selected_user_id || null;
    if (!config.selected_characters) config.selected_characters = {};
    $closeAfterLaunch.checked = !!config.close_after_launch;
  } catch (err) {
    console.warn("Could not load config:", err);
  }

  // --- Load existing sessions ---
  await refreshSessions();

  // --- Bind event listeners ---
  $settingsBtn.addEventListener("click", toggleSettings);
  $closeAfterLaunch.addEventListener("change", onCloseAfterLaunchChange);

  $playBtn.addEventListener("click", handleLaunch);

  // --- News carousel arrow buttons ---
  $newsArrowLeft.addEventListener("click", () => scrollNews(-1));
  $newsArrowRight.addEventListener("click", () => scrollNews(1));

  // --- Arrow key navigation for news carousel ---
  document.addEventListener("keydown", (e) => {
    // Only handle arrow keys when no input/select is focused
    const tag = document.activeElement?.tagName;
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;

    if (e.key === "ArrowLeft") {
      scrollNews(-1);
    } else if (e.key === "ArrowRight") {
      scrollNews(1);
    }
  });

  // --- Listen for auth-success from Tauri backend ---
  await listen("auth-success", async () => {
    setStatus("Login successful!");
    await refreshSessions();
  });

  // --- Listen for auth-error from Tauri backend ---
  await listen("auth-error", (event) => {
    setStatus(event.payload || "Unknown error");
  });

  // --- Listen for launch progress updates from backend ---
  await listen("launch-status", (event) => {
    setStatus(event.payload || "");
  });

  setStatus("Ready");

  // --- Load news and PSA (non-blocking) ---
  fetchNews();
  fetchPsa();
}

// ============================================================
// Sessions
// ============================================================

/** Fetch all sessions from the backend and re-render */
async function refreshSessions() {
  try {
    sessions = await invoke("get_sessions");
  } catch (err) {
    console.error("Failed to load sessions:", err);
    setStatus("Error loading sessions");
    sessions = [];
  }

  // Validate that selectedUserId still exists
  if (selectedUserId && !sessions.find((s) => s.sub === selectedUserId)) {
    selectedUserId = null;
    selectedCharacterId = null;
  }

  // If nothing selected but we have sessions, pick the first one
  if (!selectedUserId && sessions.length > 0) {
    selectedUserId = sessions[0].sub;
  }

  // Restore saved character for the selected user
  if (selectedUserId) {
    selectedCharacterId =
      selectedCharacterId || resolveCharacterForUser(selectedUserId);
  }

  renderAccounts();
  updatePlayButton();
}

// ============================================================
// Account selection
// ============================================================

/** Resolve the character for a user: saved preference → first available → null */
function resolveCharacterForUser(sub) {
  const session = sessions.find((s) => s.sub === sub);
  if (!session || session.accounts.length === 0) return null;
  const savedCharId = config.selected_characters?.[sub];
  if (
    savedCharId &&
    session.accounts.some((a) => a.account_id === savedCharId)
  ) {
    return savedCharId;
  }
  return session.accounts[0].account_id;
}

/** Select a session by its user sub id and persist choice */
function selectAccount(sub) {
  selectedUserId = sub;
  selectedCharacterId = null;

  selectedCharacterId = resolveCharacterForUser(sub);

  saveConfig();
  renderAccounts();
  updatePlayButton();
}

/** Select a character within the active session */
function selectCharacter(accountId) {
  selectedCharacterId = accountId;
  // Persist this character selection for the current user
  if (selectedUserId) {
    if (!config.selected_characters) config.selected_characters = {};
    config.selected_characters[selectedUserId] = accountId;
    saveConfig();
  }
  updatePlayButton();
}

// ============================================================
// Actions
// ============================================================

/** Open the Jagex login window */
async function handleSignIn() {
  try {
    setStatus("Opening login…");
    await invoke("start_login");
  } catch (err) {
    console.error("Login error:", err);
    setStatus("Login failed: " + err);
  }
}

/** Remove a session */
async function handleLogout(sub) {
  try {
    setStatus("Logging out…");
    await invoke("logout", { sub });
    await refreshSessions();
    setStatus("Logged out");
  } catch (err) {
    console.error("Logout error:", err);
    setStatus("Logout failed: " + err);
  }
}

/** Launch the game with the selected account, character, and client */
async function handleLaunch() {
  const session = sessions.find((s) => s.sub === selectedUserId);
  if (!session) {
    setStatus("No account selected");
    return;
  }

  // Resolve selected character (fall back to first)
  let charId = selectedCharacterId;
  let displayName = "";
  if (!charId || session.accounts.length === 0) {
    setStatus("No character available");
    return;
  }
  {
    const char =
      session.accounts.find((a) => a.account_id === charId) ||
      session.accounts[0];
    charId = char.account_id;
    displayName = char.display_name;
  }

  try {
    setStatus("Launching RuneLite…");
    $playBtn.disabled = true;

    await invoke("launch_runelite", {
      sessionId: session.session_id,
      characterId: charId,
      displayName: displayName,
    });

    setStatus("Game launched!");

    if (config.close_after_launch) {
      // Brief delay so the user sees "Game launched!" before the window closes
      setTimeout(async () => {
        const { getCurrentWindow } = window.__TAURI__.window;
        await getCurrentWindow().close();
      }, 500);
    }
  } catch (err) {
    console.error("Launch error:", err);
    setStatus("Launch failed: " + err);
  } finally {
    $playBtn.disabled = false;
    updatePlayButton();
  }
}

// ============================================================
// Settings
// ============================================================

function toggleSettings() {
  $settingsPanel.classList.toggle("hidden");
}

async function onCloseAfterLaunchChange() {
  config.close_after_launch = $closeAfterLaunch.checked;
  await saveConfig();
}

async function saveConfig() {
  try {
    config.selected_user_id = selectedUserId;
    await invoke("save_config", { config });
  } catch (err) {
    console.warn("Could not save config:", err);
  }
}

// ============================================================
// Rendering
// ============================================================

/** Render the accounts area */
function renderAccounts() {
  // If no sessions, show the full-width sign-in button
  if (sessions.length === 0) {
    $accountsArea.innerHTML = `
      <button id="sign-in-btn" class="sign-in-btn">
        <svg width="18" height="18" viewBox="0 0 20 20" fill="none" style="vertical-align:middle;margin-right:6px;">
          <path d="M10 10a4 4 0 1 0 0-8 4 4 0 0 0 0 8Zm-6 8a6 6 0 0 1 12 0" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>
        </svg>
        Sign In with Jagex Account
      </button>`;

    const signInBtn = $accountsArea.querySelector(".sign-in-btn");
    if (signInBtn) signInBtn.addEventListener("click", handleSignIn);
    return;
  }

  // --- Logged in: render compact horizontal account bar ---
  const activeSession =
    sessions.find((s) => s.sub === selectedUserId) || sessions[0];
  const activeSub = activeSession.sub;
  const activeUserName =
    activeSession.user.display_name ||
    activeSession.user.user_id ||
    "Jagex Account";
  const initial = activeUserName.charAt(0).toUpperCase();

  let html = `<div class="account-bar">`;

  // Account picker
  html += `<div class="account-bar-avatar">${initial}</div>`;
  if (sessions.length > 1) {
    let accountOptions = "";
    for (const session of sessions) {
      const sub = session.sub;
      const name =
        session.user.display_name || session.user.user_id || "Jagex Account";
      const sel = sub === activeSub ? "selected" : "";
      accountOptions += `<option value="${escapeHtml(sub)}" ${sel}>${escapeHtml(name)}</option>`;
    }
    html += `<select class="account-bar-select" id="account-select">${accountOptions}</select>`;
  } else {
    html += `<span class="account-bar-name">${escapeHtml(activeUserName)}</span>`;
  }

  // Separator
  html += `<span class="account-bar-sep">·</span>`;

  // Character picker
  html += `<span class="account-bar-label">as</span>`;
  if (activeSession.accounts.length > 1) {
    let charOptions = "";
    for (const acct of activeSession.accounts) {
      const sel = acct.account_id === selectedCharacterId ? "selected" : "";
      charOptions += `<option value="${escapeHtml(acct.account_id)}" ${sel}>${escapeHtml(acct.display_name)}</option>`;
    }
    html += `<select class="account-bar-select" id="char-select">${charOptions}</select>`;
  } else if (activeSession.accounts.length === 1) {
    html += `<span class="account-bar-char">${escapeHtml(activeSession.accounts[0].display_name)}</span>`;
  } else {
    html += `<span class="account-bar-char">—</span>`;
  }

  // Spacer
  html += `<div style="flex:1;"></div>`;

  // Add account button
  html += `<button class="account-bar-add" id="add-account-btn" title="Add another account">+</button>`;

  // Logout button
  html += `<button class="account-bar-logout" data-sub="${escapeHtml(activeSub)}" title="Logout">✕</button>`;

  html += `</div>`;

  $accountsArea.innerHTML = html;

  // --- Re-bind listeners ---

  // Account select dropdown
  const accountSelect = document.getElementById("account-select");
  if (accountSelect) {
    accountSelect.addEventListener("change", (e) => {
      selectAccount(e.target.value);
    });
  }

  // Character select dropdown
  const charSelect = document.getElementById("char-select");
  if (charSelect) {
    charSelect.addEventListener("change", (e) => {
      selectCharacter(e.target.value);
    });
  }

  // Add account button
  const addBtn = document.getElementById("add-account-btn");
  if (addBtn) {
    addBtn.addEventListener("click", handleSignIn);
  }

  // Logout button
  const logoutBtn = $accountsArea.querySelector(".account-bar-logout");
  if (logoutBtn) {
    logoutBtn.addEventListener("click", () => {
      handleLogout(logoutBtn.dataset.sub);
    });
  }
}

/** Enable/disable the Play button based on whether we can launch */
function updatePlayButton() {
  const canPlay = selectedUserId && sessions.length > 0;
  $playBtn.disabled = !canPlay;
}

/** Update status bar text */
function setStatus(msg) {
  if ($statusText) {
    $statusText.textContent = msg;
  }
}

// ============================================================
// Helpers
// ============================================================

/** Basic HTML escaping to avoid injection from display names */
function escapeHtml(str) {
  return String(str)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/** Format an RFC-2822 date string into a short human-readable form */
function formatNewsDate(dateStr) {
  try {
    const d = new Date(dateStr);
    if (isNaN(d.getTime())) return dateStr;
    return d.toLocaleDateString("en-GB", {
      day: "numeric",
      month: "short",
      year: "numeric",
    });
  } catch {
    return dateStr;
  }
}

// ============================================================
// News Feed
// ============================================================

const NEWS_CACHE_KEY = "portalnexus:news";
const NEWS_CACHE_TS_KEY = "portalnexus:news:ts";
const NEWS_CACHE_TTL = 6 * 60 * 60 * 1000; // 6 hours

/** Show skeleton loading placeholders in the news grid */
function showNewsSkeletons() {
  let html = "";
  for (let i = 0; i < 6; i++) {
    html += `<div class="news-skeleton" style="height:200px;"><div class="news-skeleton-shimmer"></div></div>`;
  }
  $newsGrid.innerHTML = html;
}

/** Parse RSS XML string into an array of news item objects */
function parseNewsRss(xmlString) {
  const parser = new DOMParser();
  const doc = parser.parseFromString(xmlString, "application/xml");
  const items = doc.getElementsByTagName("item");
  const results = [];

  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const title =
      item.getElementsByTagName("title")[0]?.textContent || "No Title";
    const link = item.getElementsByTagName("link")[0]?.textContent || "#";
    const pubDate = item.getElementsByTagName("pubDate")[0]?.textContent || "";
    const category =
      item.getElementsByTagName("category")[0]?.textContent || "";
    const description =
      item.getElementsByTagName("description")[0]?.textContent || "";

    // Thumbnail from <enclosure url="...">
    const enclosure = item.getElementsByTagName("enclosure")[0];
    const imageUrl = enclosure ? enclosure.getAttribute("url") || "" : "";

    results.push({ title, link, pubDate, category, description, imageUrl });
  }

  // Sort newest first
  results.sort(
    (a, b) => new Date(b.pubDate).getTime() - new Date(a.pubDate).getTime(),
  );
  return results;
}

/** Render news items into the grid */
function renderNewsItems(items) {
  if (!items || items.length === 0) {
    $newsGrid.innerHTML =
      '<div style="color:var(--text-muted);font-size:0.85rem;padding:8px 0;">No news available.</div>';
    newsItemCount = 0;
    newsScrollIndex = 0;
    updateNewsArrows();
    return;
  }

  let html = "";
  for (const item of items) {
    const dateStr = formatNewsDate(item.pubDate);
    html += `
      <div class="news-card" data-url="${escapeHtml(item.link)}">
        ${item.imageUrl ? `<img class="news-card-image" src="${escapeHtml(item.imageUrl)}" alt="" loading="lazy" />` : '<div class="news-card-image"></div>'}
        <div class="news-card-body">
          ${item.category ? `<div class="news-card-category">${escapeHtml(item.category)}</div>` : ""}
          <div class="news-card-title">${escapeHtml(item.title)}</div>
          <div class="news-card-date">${escapeHtml(dateStr)}</div>
        </div>
      </div>`;
  }

  $newsGrid.innerHTML = html;

  // Reset carousel position and update arrow visibility
  newsItemCount = items.length;
  newsScrollIndex = 0;
  applyNewsScroll();

  // Bind click handlers to open articles in external browser
  $newsGrid.querySelectorAll(".news-card").forEach((card) => {
    card.addEventListener("click", () => {
      const url = card.dataset.url;
      if (url && url.startsWith("https://")) {
        invoke("open_url", { url }).catch((e) =>
          console.warn("Failed to open URL:", e),
        );
      }
    });
  });
}

/** Calculate how many news cards are visible at once */
function visibleCardCount() {
  const gridWidth = $newsGrid.clientWidth;
  const cardWidth = 240; // min-width of .news-card
  const gap = 12; // gap in .news-grid
  return Math.max(1, Math.floor((gridWidth + gap) / (cardWidth + gap)));
}

/** Scroll the news carousel by `dir` cards (-1 = left, +1 = right) */
function scrollNews(dir) {
  const maxIndex = Math.max(0, newsItemCount - visibleCardCount());
  newsScrollIndex = Math.max(0, Math.min(maxIndex, newsScrollIndex + dir));
  applyNewsScroll();
}

/** Apply the current scroll position and update arrow visibility */
function applyNewsScroll() {
  const cards = $newsGrid.querySelectorAll(".news-card");
  if (cards.length === 0) return;

  const cardWidth = 240;
  const gap = 12;
  const offset = newsScrollIndex * (cardWidth + gap);

  // Shift cards inside the grid by applying negative margin to the first card.
  // We cannot use translateX on $newsGrid itself because its overflow:hidden
  // clip boundary would move with it, hiding content instead of revealing it.
  cards[0].style.marginLeft = offset > 0 ? `-${offset}px` : "0";

  updateNewsArrows();
}

/** Show/hide arrow buttons based on current position */
function updateNewsArrows() {
  const maxIndex = Math.max(0, newsItemCount - visibleCardCount());

  if (newsScrollIndex > 0) {
    $newsArrowLeft.classList.remove("hidden");
  } else {
    $newsArrowLeft.classList.add("hidden");
  }

  if (newsScrollIndex < maxIndex) {
    $newsArrowRight.classList.remove("hidden");
  } else {
    $newsArrowRight.classList.add("hidden");
  }
}

/** Fetch the OSRS news feed (with 6-hour localStorage cache) */
async function fetchNews() {
  // Check cache first
  try {
    const cachedTs = localStorage.getItem(NEWS_CACHE_TS_KEY);
    const cachedData = localStorage.getItem(NEWS_CACHE_KEY);
    if (cachedTs && cachedData) {
      const age = Date.now() - parseInt(cachedTs, 10);
      if (age < NEWS_CACHE_TTL) {
        const items = JSON.parse(cachedData);
        renderNewsItems(items);
        return;
      }
    }
  } catch {
    // Cache read failed, proceed to fetch
  }

  // Show loading skeletons
  showNewsSkeletons();

  try {
    const xmlString = await invoke("fetch_news");
    const items = parseNewsRss(xmlString);
    renderNewsItems(items);

    // Persist to cache
    try {
      localStorage.setItem(NEWS_CACHE_KEY, JSON.stringify(items));
      localStorage.setItem(NEWS_CACHE_TS_KEY, String(Date.now()));
    } catch {
      // localStorage full or unavailable — not critical
    }
  } catch (err) {
    console.error("Failed to fetch news:", err);
    $newsGrid.innerHTML =
      '<div style="color:var(--text-muted);font-size:0.85rem;padding:8px 0;">Could not load news.</div>';
  }
}

// ============================================================
// PSA (Public Service Announcement)
// ============================================================

const PSA_FETCH_INTERVAL = 10 * 60 * 1000; // re-check every 10 minutes
let psaLastFetchTime = 0;
let psaTimerId = null;

/** Fetch and display the OSRS PSA banner */
async function fetchPsa() {
  try {
    const jsonString = await invoke("fetch_psa");
    const data = JSON.parse(jsonString);

    if (data.psaEnabled && data.psaMessage) {
      $psaText.textContent = data.psaMessage;
      $psaBanner.classList.remove("hidden");
    } else {
      $psaBanner.classList.add("hidden");
    }
  } catch (err) {
    console.warn("Could not fetch PSA:", err);
    $psaBanner.classList.add("hidden");
  }
  psaLastFetchTime = Date.now();
  schedulePsaPoll();
}

/** Schedule the next PSA poll, respecting the 10-minute interval */
function schedulePsaPoll() {
  if (psaTimerId !== null) {
    clearTimeout(psaTimerId);
    psaTimerId = null;
  }
  if (document.hidden) return; // Don't schedule while hidden
  const elapsed = Date.now() - psaLastFetchTime;
  const delay = Math.max(0, PSA_FETCH_INTERVAL - elapsed);
  psaTimerId = setTimeout(fetchPsa, delay);
}

// Pause/resume PSA polling based on page visibility
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    // Page is hidden — cancel any pending poll
    if (psaTimerId !== null) {
      clearTimeout(psaTimerId);
      psaTimerId = null;
    }
  } else {
    // Page is visible again — schedule poll respecting the interval
    schedulePsaPoll();
  }
});

// ============================================================
// Boot
// ============================================================
document.addEventListener("DOMContentLoaded", init);
