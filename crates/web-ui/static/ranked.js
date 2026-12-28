"use strict";

const byId = id => document.getElementById(id);
const choices = ["source", "admission", "rescore"];
const defaults = { source: "lexical", admission: "or", rescore: "blend" };
const examples = {
  en: ["Quantum field theory", "Population of Lisbon", "Biggest typhoon"],
  fr: ["Trou noir", "Plan Marshall", "Architecture gothique"],
};
let lang = "en", info, pending, current = 1;
let selectedQuery = "";

function node(tag, text, className) {
  const el = document.createElement(tag);
  if (text !== undefined) el.textContent = text;
  if (className) el.className = className;
  return el;
}

function number(value) {
  return value.toLocaleString("en-US");
}

function elapsed(ns) {
  return (ns / 1e6).toFixed(ns < 1e5 ? 3 : 2) + " ms";
}

function item(dl, term, value) {
  dl.append(node("dt", term), node("dd", value));
}

function drawStages(response) {
  const { timings, matched, admitted, consumed } = response;
  byId("time").textContent = elapsed(timings.total_ns);
  byId("quick-time").textContent = elapsed(timings.total_ns);
  const stages = byId("stages");
  stages.replaceChildren();
  for (const [key, name] of Object.entries({
    prepare_ns: "Lookup", lexical_ns: "Quorum + L1", dense_ns: "Dense",
    fusion_ns: "Fusion", features_ns: "Features", rerank_ns: "Reranking",
  })) {
    if (!timings[key]) continue;
    const row = node("div", undefined, "stage");
    const title = node("div", undefined, "section-top");
    title.append(node("span", name), node("span", elapsed(timings[key])));
    const track = node("div", undefined, "track");
    const fill = node("div");
    fill.style.width = (100 * timings[key] / Math.max(1, timings.total_ns)) + "%";
    track.append(fill);
    row.append(title, track);
    stages.append(row);
  }
  const counts = byId("counts");
  counts.replaceChildren();
  if (matched !== null) {
    item(counts, "Any match", number(matched));
    item(counts, "Passed quorum", number(admitted));
  }
  if (response.plan.source === "hybrid") {
    item(counts, "Lexical / dense used", consumed.join(" / "));
    item(counts, "Overlapping", consumed[0] + consumed[1] - response.candidates);
  }
  item(counts, "Candidates", number(response.candidates));
  byId("measure").hidden = false;
}

function highlight(container, text, query) {
  // Display convenience only. Rust tokenization and scoring are authoritative.
  const pattern = /[\p{L}\p{N}\p{M}]+/gu;
  const fold = s => s.normalize("NFKC").toLowerCase();
  const tokens = new Set((query.match(pattern) || []).map(fold));
  let cursor = 0;
  for (const m of text.matchAll(pattern)) {
    if (!tokens.has(fold(m[0]))) continue;
    container.append(text.slice(cursor, m.index), node("mark", m[0]));
    cursor = m.index + m[0].length;
  }
  container.append(text.slice(cursor));
}

function scoreDetail(hit, plan) {
  const detail = node("details");
  const values = node("dl");
  const fmt = x => x.toFixed(4);
  const [lexical, dense] = hit.source_ranks;
  const cfg = info.settings.lexical;
  const scoreName = plan.rescore === "blend" ? "Blended score" :
    plan.rescore === "l2" ? "Model margin" : plan.source === "dense" ? "Cosine" :
    plan.source === "hybrid" ? "Fusion score" : "Lexical score";
  if (lexical) {
    item(values, "Lexical rank", "#" + lexical);
    const l = hit.lexical;
    if (plan.source !== "body") {
      item(values, "Title BM25 × " + cfg.title_weight, fmt(l.bm25[0] * cfg.title_weight));
      item(values, "Proximity bonus", fmt(l.proximity_bonus));
    }
    item(values, "Body BM25", fmt(l.bm25[1]));
    item(values, "Matched words", l.matched_terms);
    item(values, "Lexical score", fmt(l.score));
  }
  if (dense) {
    item(values, "Dense rank", "#" + dense);
    item(values, "Cosine", fmt(hit.cosine));
  }
  if (plan.source === "hybrid") item(values, "Reciprocal rank fusion", fmt(hit.base_score));
  if (hit.margin !== null) {
    item(values, "Rank before reranking", "#" + hit.base_rank);
    item(values, "Pairwise margin", fmt(hit.margin));
    if (plan.rescore === "blend") {
      item(values, "Relative lexical score", fmt(hit.relative));
      item(values, "Margin × " + info.settings.blend, fmt(info.settings.blend * hit.margin));
      item(values, "Blended score", fmt(hit.score));
    }
  }
  item(values, "Local passage ID", plan.lang + "/" + hit.id);
  detail.append(node("summary", scoreName + " " + fmt(hit.score)), values);
  return detail;
}

function renderPassage(row, query, plan) {
  const { hit, rank, title, text, url } = row;
  const li = node("li");
  const heading = node("div", undefined, "row-title");
  const name = node("h3");
  name.lang = plan.lang;
  if (url.startsWith("https://" + plan.lang + ".wikipedia.org/wiki/")) {
    const link = node("a", title);
    link.href = url;
    link.rel = "noreferrer";
    link.target = "_blank";
    link.title = "Open the current article on Wikipedia in a new tab";
    link.append(node("span", "↗", "external"));
    name.append(link);
  } else {
    name.textContent = title;
  }
  heading.append(name);
  const shift = hit.base_rank - rank;
  if (shift) {
    const delta = node("span", (shift > 0 ? "↑ " : "↓ ") + Math.abs(shift), "shift");
    if (shift < 0) delta.classList.add("down");
    delta.title = "Moved from rank " + hit.base_rank + " after reranking";
    delta.setAttribute("aria-label", delta.title);
    heading.append(delta);
  }
  const body = node("p", undefined, "passage clipped");
  body.lang = plan.lang;
  highlight(body, text, query);
  const meta = node("div", undefined, "meta");
  if (plan.source === "hybrid") {
    const [l, d] = hit.source_ranks;
    meta.append(node("span", l && d ? "Both sources" : l ? "Lexical" : "Dense", "tag"));
  }
  const expand = node("button", "Full passage", "quiet");
  expand.setAttribute("aria-expanded", "false");
  expand.onclick = () => {
    const clipped = body.classList.toggle("clipped");
    expand.textContent = clipped ? "Full passage" : "Show less";
    expand.setAttribute("aria-expanded", String(!clipped));
  };
  meta.append(expand);
  li.append(node("span", String(rank).padStart(2, "0"), "rank"), heading, body, meta,
            scoreDetail(hit, plan));
  return li;
}

function setLanguage(value) {
  lang = value === "fr" ? "fr" : "en";
  for (const btn of document.querySelectorAll("[data-lang]")) {
    btn.setAttribute("aria-pressed", String(lang === btn.dataset.lang));
  }
  byId("suggestions").replaceChildren(...examples[lang].map(text => {
    const button = node("button", text);
    button.type = "button";
    button.lang = lang;
    button.onclick = () => {
      byId("q").value = text;
      search(1);
    };
    return button;
  }));
  byId("q").lang = lang;
  byId("collection").textContent = "MIRACL · " + lang.toUpperCase() + " · " +
    number(info[lang].documents) + " passages";
}

function planFromControls() {
  const source = byId("source").value;
  const gate = byId("admission");
  const rescore = byId("rescore");
  gate.disabled = source === "body" || source === "dense";
  rescore.disabled = source === "body";
  for (const [control, fallback] of [[gate, "or"], [rescore, "none"]]) {
    if (control.disabled) {
      control.dataset.saved ??= control.value;
      control.value = fallback;
    } else if (control.dataset.saved) {
      control.value = control.dataset.saved;
      delete control.dataset.saved;
    }
  }
  const plan = {
    lang, source, admission: gate.disabled ? "or" : gate.value,
    rescore: rescore.disabled ? "none" : rescore.value,
  };
  const explain = {
    body: "BM25 scores body words only. This baseline has no title or proximity boost.",
    lexical: "BM25 scores title and body separately, with bonuses for phrases and close matches.",
    dense: "Cosine similarity in " + info[lang].dimensions + " dimensions learned from word co-occurrence.",
    hybrid: "Reciprocal rank fusion alternates lexical and dense hits until it has 100 distinct passages.",
  };
  const quorum = {
    or: "",
    half: "At least half of the distinct words must match.",
    boosted: "A margin of " + info.settings.quorum_margin + " targeted the half-match rule’s average count on validation.",
    recall: "A margin of " + info.settings.recall_margin + " targeted the half-match rule’s recall on validation.",
    equal_count: "The lexical gate keeps as many hits as the half-match rule.",
  };
  const rerank = {
    none: "",
    l2: "A pairwise tree model orders the candidates.",
    blend: "Final score adds " + info.settings.blend + " × the model margin to the relative lexical score.",
  };
  byId("description").textContent = [explain[source], quorum[plan.admission], rerank[plan.rescore]]
    .filter(Boolean).join(" ");
  return plan;
}

function errorMessage(error) {
  byId("summary").textContent = "Search unavailable";
  byId("notice").textContent = error.message;
  byId("notice").hidden = false;
  byId("measure").hidden = byId("pages").hidden = true;
  byId("quick-time").textContent = "";
  byId("list").replaceChildren();
  byId("results").setAttribute("aria-busy", "false");
}

async function search(page, push = true, focus = false) {
  if (!info) return;
  const plan = planFromControls();
  const query = byId("q").value.trim();
  if (!query) {
    byId("q").focus();
    byId("q").setCustomValidity("Enter a question or keyword.");
    byId("q").reportValidity();
    return;
  }
  byId("q").setCustomValidity("");
  if (focus && query !== selectedQuery) page = 1;
  pending?.abort();
  const controller = new AbortController();
  pending = controller;
  byId("results").setAttribute("aria-busy", "true");
  byId("notice").hidden = true;
  try {
    const res = await fetch("/api/rank", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({query, plan, page}), signal: controller.signal,
    });
    if (!res.ok) {
      const detail = res.headers.get("content-type")?.includes("application/json") ?
        (await res.json()).error : "Check the request and try again.";
      throw new Error(detail);
    }
    const response = await res.json();
    if (pending !== controller) return;
    if (push) {
      const path = "/?" + new URLSearchParams({q: query, ...plan, page});
      if (path !== location.pathname + location.search) history.pushState(null, "", path);
    }
    current = page;
    selectedQuery = query;
    const {items, candidates} = response;
    byId("list").replaceChildren(...items.map(row => renderPassage(row, query, plan)));
    byId("summary").textContent = items.length
      ? "Results " + items[0].rank + "–" + items.at(-1).rank + " of " + candidates
      : "No passages on this page";
    if (!items.length) {
      byId("notice").hidden = false;
      byId("notice").textContent = page > 1 ? "Return to the previous page." :
        "Try fewer words, another collection, or a less restrictive quorum.";
    }
    byId("pages").hidden = candidates <= 10 && page === 1;
    byId("page").textContent = "Page " + page + " of " + Math.max(1, Math.ceil(candidates / 10));
    byId("prev").disabled = page === 1;
    byId("next").disabled = page * 10 >= candidates;
    drawStages(response);
    byId("results").setAttribute("aria-busy", "false");
    if (focus) {
      byId("summary").focus({ preventScroll: true });
      byId("summary").scrollIntoView({block: "start"});
    }
  } catch (error) {
    if (pending === controller && error.name !== "AbortError") errorMessage(error);
  }
}

function setPlan(settings) {
  for (const key of choices) {
    const select = byId(key);
    delete select.dataset.saved;
    select.value = settings[key];
    if (!select.value) select.value = defaults[key];
  }
}

function restore() {
  const params = Object.fromEntries(new URLSearchParams(location.search));
  setLanguage(params.lang);
  setPlan(params);
  byId("q").value = params.q?.trim() || examples[lang][0];
  const page = Number(params.page);
  search(Number.isInteger(page) && page >= 1 && page <= 10 ? page : 1, false);
}

byId("about").onclick = () => byId("data").showModal();
byId("options").onclick = event => {
  const btn = event.currentTarget;
  btn.setAttribute("aria-expanded", String(btn.getAttribute("aria-expanded") !== "true"));
};
byId("search").onsubmit = event => {
  event.preventDefault();
  search(1);
};
byId("q").oninput = event => event.target.setCustomValidity("");
byId("prev").onclick = () => search(current - 1, true, true);
byId("next").onclick = () => search(current + 1, true, true);
byId("reset").onclick = () => { setPlan(defaults); search(1); };
for (const key of choices) byId(key).onchange = () => search(1);
for (const button of document.querySelectorAll("[data-lang]")) {
  button.onclick = () => {
    if (!info || lang === button.dataset.lang) return;
    const pos = examples[lang].indexOf(byId("q").value.trim());
    setLanguage(button.dataset.lang);
    if (pos >= 0 || !byId("q").value.trim()) byId("q").value = examples[lang][Math.max(pos, 0)];
    search(1);
  };
}
fetch("/api/rank").then(r => {
  if (!r.ok) throw new Error("Could not open the passage collections.");
  return r.json();
}).then(data => {
  info = data;
  byId("totals").textContent = number(data.en.documents) + " English passages and " +
    number(data.fr.documents) + " French passages.";
  window.addEventListener("popstate", restore);
  restore();
}).catch(errorMessage);
