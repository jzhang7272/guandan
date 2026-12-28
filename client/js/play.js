// Your hand + action buttons during Playing, reading picker (UI_SPEC §3.4, §3.5).
//
// Server actions: Play (Play button, reading picker), Pass and TakeBack
// (GAME_PAGE_V3_SPEC §1: undo your last play or pass until the next player
// acts; house rule #10). Local UI
// state: store.selected (indices into your_hand — hands have duplicates, so
// never card values). The hand itself (stacks, groups, their toolbar and
// tapping to select) is hand.js renderHand().
// main.js wraps renderReadingPicker() in the modal overlay, so it returns
// just the box content.
import { el } from "./dom.js";
import { store, update } from "./store.js";
import { send } from "./net.js";
import { renderHand } from "./hand.js";
import { comboLabel, seatName } from "./format.js";
import { t } from "./i18n.js";

function playingPhase() {
  return store.state?.room?.InGame?.phase?.Playing ?? null;
}

// Selected indices that still point into the hand, in hand order. (net.js
// clears the selection whenever your_hand changes; the filter is just a
// guard against a stale index.)
function selectedIndices(hand) {
  return [...store.selected].filter((i) => i >= 0 && i < hand.length).sort((a, b) => a - b);
}

function clearSelection() {
  store.selected.clear();
  update();
}

// ---------- §3.4 your hand & action buttons ----------

export function renderPlayControls() {
  const s = store.state;
  const p = playingPhase();
  if (!s || !p) return null;

  const hand = p.your_hand || [];
  const you = s.your_seat;
  const yourTurn = p.turn === you;
  const trickEmpty = (p.trick || []).length === 0;
  const picked = selectedIndices(hand);

  const canPlay = yourTurn && picked.length > 0;
  const canPass = yourTurn && !trickEmpty;
  // The server says when a take back is possible (only for the player who
  // just played or passed, until the next player acts; also right after a
  // trick-ending pass, when the trick area is empty). Absent → no.
  const canTakeBack = p.can_take_back === true;

  const onPlay = () => {
    if (!canPlay) return;
    // Hand order, duplicates included (Decision 17: Play.cards is in hand order).
    send({ type: "Play", cards: picked.map((i) => hand[i]), declared: null });
  };
  const onPass = () => {
    if (canPass) send({ type: "Pass" });
  };
  const onTakeBack = () => {
    if (canTakeBack) send({ type: "TakeBack" });
  };

  // No visible status bar: whose turn it is shows on the table (TURN badge)
  // and as the gold glow on this panel (is-your-turn). Screen readers still
  // get it as a polite live line.
  let statusText;
  if (hand.length === 0) statusText = t("play.out");
  else if (yourTurn) statusText = trickEmpty ? t("play.yourLead") : t("play.yourTurn");
  else statusText = t("play.waitingFor", { name: seatName(s.seats, p.turn) });
  const srStatus = el("span", { class: "sr-only", role: "status" }, statusText);

  const lastTrickBtn = p.last_trick
    ? el("button", {
      type: "button",
      class: `last-trick-toggle${store.showLastTrick ? " is-on" : ""}`,
      "aria-pressed": store.showLastTrick ? "true" : "false",
      onClick: () => { store.showLastTrick = !store.showLastTrick; update(); },
    }, t("table.lastTrick"))
    : null;
  const takeBackBtn = el("button", {
    type: "button",
    class: "take-back-btn",
    disabled: !canTakeBack,
    title: t("play.takeBackTitle"),
    onClick: onTakeBack,
  }, t("play.takeBack"));

  // You're out: no hand, no Play / Pass. One line saying so (+ Last trick);
  // Take back stays on the right, since it can undo the play that took you
  // out until the next player acts.
  if (hand.length === 0) {
    return el("section", { class: "play-controls is-out" },
      el("div", { class: "out-row" },
        el("span", { class: "out-note" }, t("play.out")),
        lastTrickBtn),
      el("div", { class: "side-actions" }, takeBackBtn));
  }

  // Stacks + groups; tapping toggles store.selected (multi-select). Your
  // name, count and TURN are on your plate under the felt (table.js).
  // Deselect, the selected count and Last trick join hand.js's top row
  // (Group / Ungroup / Clear groups).
  const row = renderHand();
  const toolbar = row.querySelector(".hand-toolbar");
  toolbar.append(el("button", { type: "button", disabled: picked.length === 0, onClick: clearSelection }, t("play.clear")));
  if (picked.length > 0) toolbar.append(el("span", { class: "play-picked" }, t("play.selected", { n: picked.length })));
  if (lastTrickBtn) toolbar.append(lastTrickBtn);

  // Play / Pass / Take back, stacked on the right (a bottom bar on phones).
  const side = el("div", { class: "side-actions" },
    el("button", { type: "button", class: "primary", disabled: !canPlay, onClick: onPlay }, t("play.play")),
    el("button", { type: "button", disabled: !canPass, onClick: onPass }, t("play.pass")),
    takeBackBtn,
  );

  return el("section", { class: `play-controls${yourTurn ? " is-your-turn" : ""}` }, row, side, srStatus);
}

// ---------- §3.5 reading picker ----------

// main.js renders this inside a modal overlay while store.reading is set.
export function renderReadingPicker() {
  const reading = store.reading;
  if (!reading) return null;
  const level = playingPhase()?.level ?? store.lastLevel;

  const close = () => {
    store.reading = null;
    update();
  };
  const pick = (option) => {
    send({ type: "Play", cards: reading.cards, declared: option.combo });
    close();
  };

  return el("div", { class: "reading-picker", role: "dialog", "aria-label": t("reading.title") },
    el("h2", {}, t("reading.title")),
    el("div", { class: "reading-options" },
      (reading.options || []).map((option) =>
        el("button", { type: "button", class: "reading-option", onClick: () => pick(option) },
          comboLabel(option, level))),
    ),
    el("div", { class: "reading-actions" },
      el("button", { type: "button", onClick: close }, t("common.cancel"))),
  );
}
