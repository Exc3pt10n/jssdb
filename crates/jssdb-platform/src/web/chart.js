"use strict";

// Charts of reports. They get the numbers as the table shows them, so both always agree.

const SVG = "http://www.w3.org/2000/svg";
/** An SVG element. Text never becomes markup. */
function svg(tag, attributes = {}, ...children) {
  const e = document.createElementNS(SVG, tag);
  for (const [n, v] of Object.entries(attributes)) e.setAttribute(n, v);
  e.append(...children);
  return e;
}

/** More colours nobody can tell apart. */
const MAX_SERIES = 8;
/** What fits along the axis of each kind. */
const MAX_ALONG = { linien: 500, saeulen: 100, balken: 50 };
const HEIGHT = 260;

/** `"-1.234,50 kWh"` as a number, null for an empty cell or a sum of different units. */
const number = (shown) => (shown === "" || shown === "*" ? null : Number(shown.split(" ")[0].replaceAll(".", "").replace(",", ".")));
/** The unit behind a number. */
const unitOf = (shown) => shown.split(" ").slice(1).join(" ");

/** One plot for each unit, since they have nothing to do with each other. */
function byUnit(plot, notes) {
  const all = plot.series.flatMap((s) => s.shown);
  if (all.includes("*")) notes.push("Wo * steht, kommen verschiedene Einheiten zusammen. Das fehlt im Diagramm.");
  const units = [...new Set(all.filter((v) => v !== "" && v !== "*").map(unitOf))];
  if (!units.some((u) => u)) return [plot];
  return units.map((unit) => ({
    ...plot,
    axis: `${plot.axis} ${unit}`,
    title: unit ? `${plot.title} (${unit})` : plot.title,
    series: plot.series.map((s) => ({ ...s, shown: s.shown.map((v) => (v !== "*" && unitOf(v) === unit ? v : "")) })),
  }));
}

/** The colour of a series by report and name. A filter must not give what remains another one. */
const colours = new Map();
function coloursOf(page, names) {
  const known = colours.get(page) ?? new Map();
  colours.set(page, known);
  const taken = new Set();
  const out = names.map((n) => {
    const c = known.get(n);
    if (c === undefined || taken.has(c)) return null;
    taken.add(c);
    return c;
  });
  return out.map((c, i) => {
    if (c !== null) return c;
    for (c = 0; taken.has(c);) c += 1;
    taken.add(c);
    known.set(names[i], c);
    return c;
  });
}

const canvas = document.createElement("canvas").getContext("2d");
function widthOf(text) {
  canvas.font = "12px system-ui, 'Segoe UI', sans-serif";
  // The page shows digits that are all as wide as a 0.
  return canvas.measureText(text.replace(/\d/g, "0")).width;
}
/** Shortened so that it fits. */
function fitted(text, width) {
  if (widthOf(text) <= width) return text;
  let n = text.length;
  while (n > 1 && widthOf(`${text.slice(0, n)}…`) > width) n -= 1;
  return `${text.slice(0, n)}…`;
}

/** Points in time without what is the same for all: seconds, hours or the day. */
function shortTimes(names) {
  const parts = names.map((n) => /^(\d{4}-\d\d-\d\d) (\d\d:\d\d)(:\d\d(?:\.\d+)?)$/.exec(n));
  if (!parts.length || parts.includes(null)) return names;
  const [seconds, clock] = [parts.some((p) => !/^:[0.]+$/.test(p[3])), parts.some((p) => p[2] !== "00:00")];
  if (!seconds && !clock) return parts.map((p) => p[1]);
  const oneDay = new Set(parts.map((p) => p[1])).size === 1;
  return parts.map((p) => `${oneDay ? "" : `${p[1]} `}${p[2]}${seconds ? p[3] : ""}`);
}

const compact = new Intl.NumberFormat("de-DE", { notation: "compact", maximumFractionDigits: 2 });
const plain = new Intl.NumberFormat("de-DE", { maximumFractionDigits: 6 });

/** Round values from the smallest to the largest, always with 0. Little on the other side of 0 gets none of its own, or it would take room from all the rest. */
function ticksOf(low, high) {
  const [from, to] = [Math.min(0, low), Math.max(0, high)];
  if (from === to) return [0, 1];
  const rough = (to - from) / 4;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].find((s) => s * power >= rough * 0.999) * power;
  const out = [];
  const first = -from < step / 4 ? 0 : from;
  const last = to < step / 4 ? 0 : to;
  for (let i = Math.floor(first / step + 1e-9); out.length < 12; i += 1) {
    out.push(i * step);
    if (i * step >= last - step * 1e-9) break;
  }
  return out;
}

/** A bar from 0 to its value, with round corners only at the value. */
function bar(x, y, w, h, round) {
  const r = Math.min(4, w / 2, h / 2);
  const corner = { top: [r, r, 0, 0], bottom: [0, 0, r, r], right: [0, r, r, 0], left: [r, 0, 0, r] }[round];
  const [a, b, c, d] = corner;
  return `M${x + a},${y}H${x + w - b}q${b},0 ${b},${b}V${y + h - c}q0,${c} ${-c},${c}H${x + d}q${-d},0 ${-d},${-d}V${y + a}q0,${-a} ${a},${-a}Z`;
}

/** The plots of a report: `{ title, along, series: [{ name, shown }], axis }`, and what was left out. */
function plotsOf(kind, r) {
  const notes = [];
  // Sums would be counted twice. Of a hierarchy the uppermost level is drawn.
  const lines = r.daten.filter(([, , sum, level], i) => !sum && !(level > 0) && i !== r.uebrige);
  // All others together would dwarf the ones that the reader wants to compare.
  if (r.uebrige !== null) notes.push(`Ohne „${r.daten[r.uebrige][0][0]}“. Die Zeile steht in der Tabelle.`);
  if (r.hierarchie !== null && !r.struktur) notes.push("Das Diagramm zeigt die oberste Ebene der Hierarchie.");
  const names = lines.map(([keys]) => keys.join(" · "));
  // What each line is about, as pairs of a Merkmal and its value.
  const rows = lines.map(([keys]) => keys.map((k, i) => [r.zeilen[i], k]));
  const count = r.kennzahlen.length;
  const drawn = r.kennzahlen.map((k, i) => [k, i]).filter(([, i]) => r.achsen[i] !== null);
  let plots;
  if (!r.spalte) {
    const axes = [...new Set(drawn.map(([, i]) => r.achsen[i]))];
    plots = axes.map((axis) => {
      const own = drawn.filter(([, i]) => r.achsen[i] === axis);
      return { axis, title: own[0][0], along: names, keys: rows, of: "", series: own.map(([name, i]) => ({ name, shown: lines.map((l) => l[1][i]) })) };
    });
  } else {
    plots = drawn.map(([title, i]) => {
      const cell = (l, w) => l[1][w * count + i];
      return kind === "balken"
        ? { axis: r.achsen[i], title, along: names, keys: rows, of: r.spalte, series: r.werte.map((name, w) => ({ name, keys: [[r.spalte, name]], shown: lines.map((l) => cell(l, w)) })) }
        : { axis: r.achsen[i], title, along: r.werte, keys: r.werte.map((w) => [[r.spalte, w]]), of: r.zeilen.join(" · "), series: lines.map((l, n) => ({ name: names[n], keys: rows[n], shown: r.werte.map((_, w) => cell(l, w)) })) };
    });
  }
  plots = plots.flatMap((p) => byUnit(p, notes));
  const size = (s) => s.shown.reduce((sum, v) => sum + Math.abs(number(v) ?? 0), 0);
  for (const p of plots) {
    // Such as a plan that nobody has begun.
    const filled = p.series.filter((s) => s.shown.some((v) => v !== ""));
    if (filled.length) p.series = filled;
    // A bar of 0 cannot be seen, so its colour would be looked for in vain.
    const seen = p.series.filter((s) => size(s) > 0);
    if (kind !== "linien" && seen.length) p.series = seen;
    if (p.series.length > MAX_SERIES) {
      const kept = [...p.series].sort((a, b) => size(b) - size(a)).slice(0, MAX_SERIES);
      notes.push(`${p.title}: Das Diagramm zeigt die ${MAX_SERIES} größten von ${p.series.length}. Alle stehen in der Tabelle.`);
      p.series = p.series.filter((s) => kept.includes(s));
    }
    if (p.along.length > MAX_ALONG[kind]) {
      notes.push(`Das Diagramm zeigt die ersten ${MAX_ALONG[kind]} von ${p.along.length}. Alle stehen in der Tabelle.`);
      p.along = p.along.slice(0, MAX_ALONG[kind]);
      p.series.forEach((s) => { s.shown = s.shown.slice(0, MAX_ALONG[kind]); });
    }
    p.series.forEach((s) => { s.values = s.shown.map(number); });
  }
  // An empty frame would only be in the way.
  const missing = plots.filter((p) => p.series.every((s) => s.values.every((v) => v === null)));
  if (missing.length) notes.push(`Ohne Werte: ${[...new Set(missing.map((p) => p.title))].join(", ")}.`);
  plots = plots.filter((p) => !missing.includes(p));
  // Plots of the same thing get the same scale, or a plan would look as large as what it plans.
  for (const p of plots) {
    const all = plots.filter((o) => o.axis === p.axis).flatMap((o) => o.series.flatMap((s) => s.values)).filter((v) => v !== null);
    const [low, high] = [all.reduce((a, b) => Math.min(a, b), 0), all.reduce((a, b) => Math.max(a, b), 0)];
    p.ticks = ticksOf(low, high);
    p.ends = [Math.min(low, p.ticks[0]), Math.max(high, p.ticks.at(-1))];
  }
  return { plots, notes: [...new Set(notes)] };
}

const tip = document.createElement("div");
tip.id = "wert";
tip.hidden = true;
tip.setAttribute("role", "status");
document.body.append(tip);

/** Show all series at a place along the axis, beside the point `x`, `y` of the window. */
function showTip(plot, slots, i, x, y, help) {
  const rows = plot.series.map((s, n) => {
    const key = el("i", { className: `reihe r${slots[n]}` });
    return el("div", {}, key, el("b", { textContent: s.shown[i] || "–" }), plot.series.length > 1 ? ` ${s.name}` : "");
  });
  tip.replaceChildren(el("p", { textContent: plot.along[i] }), ...rows, ...(help ? [el("p", { className: "hilfe", textContent: help })] : []));
  tip.hidden = false;
  const box = tip.getBoundingClientRect();
  tip.style.left = `${x + 14 + box.width > innerWidth ? Math.max(4, x - 14 - box.width) : x + 14}px`;
  tip.style.top = `${Math.max(4, Math.min(y - 10, innerHeight - box.height - 4))}px`;
}

/** One plot, `width` pixels wide or more if its bars need that. `open` is called with what the reader wants to know more about. */
function draw(kind, plot, slots, width, open) {
  const { along, series, ticks } = plot;
  const [low, high] = plot.ends;
  const flat = kind === "balken";
  const large = Math.max(Math.abs(low), Math.abs(high)) >= 10_000;
  const labels = ticks.map((t) => (large ? compact : plain).format(t));
  const widest = Math.max(...labels.map(widthOf));
  const n = series.length;
  const marks = svg("g");
  const hover = svg("g", { class: "zeiger" });
  const back = svg("g");
  // Below bars, in front of them while they scroll.
  const axis = svg("g", { class: "achse" });
  let place;
  let height = HEIGHT;
  let at;
  const text = (x, y, anchor, content, full) => {
    const t = svg("text", { x, y, "text-anchor": anchor }, content);
    if (full && full !== content) t.append(svg("title", {}, full));
    return t;
  };
  if (flat) {
    const thick = n === 1 ? 18 : Math.max(8, Math.min(16, 48 / n));
    const band = n * (thick + 2) + 12;
    const left = Math.min(width * 0.4, Math.max(...along.map(widthOf)) + 12);
    const room = (texts) => Math.max(0, ...texts.map((t) => widthOf(t) + 10));
    const ends = Math.max(widest / 2 + 4, n === 1 ? room(series[0].shown) : 0);
    // Only what is below 0 has its number on the left.
    const before = n === 1 ? room(series[0].shown.filter((_, i) => series[0].values[i] < 0)) : 0;
    const span = Math.max(60, width - left - ends - before);
    const start = left + before;
    const x = (v) => start + ((v - low) / (high - low)) * span;
    height = along.length * band + 28;
    let last = -Infinity;
    ticks.forEach((t, i) => {
      back.append(svg("line", { x1: x(t), x2: x(t), y1: 0, y2: height - 24, class: t === 0 ? "null" : "" }));
      if (x(t) - last < widest + 10) return;
      last = x(t);
      axis.append(text(x(t), height - 8, "middle", labels[i]));
    });
    axis.prepend(svg("rect", { x: 0, y: height - 24, width, height: 24 }));
    along.forEach((name, i) => {
      marks.append(text(left - 8, i * band + band / 2 + 4, "end", fitted(name, left - 10), name));
      series.forEach((s, k) => {
        const v = s.values[i];
        if (v === null) return;
        const [a, b] = [Math.min(x(0), x(v)), Math.max(x(0), x(v))];
        const y = i * band + 6 + k * (thick + 2);
        marks.append(svg("path", { d: bar(a, y, b - a, thick, v < 0 ? "left" : "right"), class: `fuellung r${slots[k]}`, "data-reihe": k }));
        if (n === 1) marks.append(text(v < 0 ? a - 5 : b + 5, y + thick / 2 + 4, v < 0 ? "end" : "start", s.shown[i]));
      });
    });
    place = (i) => hover.replaceChildren(svg("rect", { x: 0, y: i * band, width, height: band }));
    at = (_, y) => Math.floor(y / band);
  } else {
    const left = widest + 10;
    // Names at the ends of lines, if they stand far enough apart.
    const y = (v) => height - 28 - ((v - low) / (high - low)) * (height - 28 - 10);
    const ends = kind === "linien" && n > 1 && n <= 4 ? series.map((s, k) => [y(s.values.at(-1) ?? NaN), k]).sort((a, b) => a[0] - b[0]) : [];
    const named = ends.length > 0 && ends.every(([v], i) => !Number.isNaN(v) && (i === 0 || v - ends[i - 1][0] >= 15));
    const right = named ? Math.min(width * 0.25, Math.max(...series.map((s) => widthOf(s.name))) + 14) : 12;
    if (kind === "saeulen") width = Math.max(width, left + right + along.length * (n * 5 + 6));
    const span = Math.max(40, width - left - right);
    const band = kind === "linien" ? span / Math.max(1, along.length - 1) : span / along.length;
    const middle = (i) => (kind === "linien" ? (along.length === 1 ? left + span / 2 : left + i * band) : left + (i + 0.5) * band);
    ticks.forEach((t, i) => {
      back.append(svg("line", { x1: left, x2: left + span, y1: y(t), y2: y(t), class: t === 0 ? "null" : "" }));
      back.append(text(left - 8, y(t) + 4, "end", labels[i]));
    });
    // As many names as have room, each at least partly readable.
    const names = shortTimes(along);
    const most = Math.max(...names.map(widthOf));
    // The beginning of a time or number says something wrong, that of another name helps.
    const least = names.every((n) => /^-?\d/.test(n)) ? Math.min(most, span / 2) : Math.min(most, 60);
    const every = Math.max(1, Math.ceil((least + 12) / band));
    // From the end, because the latest time matters most.
    let free = Infinity;
    along.forEach((_, k) => {
      const i = along.length - 1 - k;
      if (k % every) return;
      // At the edges a name stands beside its place rather than being cut off.
      const half = Math.min(widthOf(names[i]), band * every - 8) / 2;
      const x = Math.max(half + 4, Math.min(width - half - 4, middle(i)));
      if (x + half + 4 > free) return;
      free = x - half - 4;
      back.append(text(x, height - 8, "middle", fitted(names[i], Math.max(2 * half, 24) + 1), along[i]));
    });
    if (kind === "linien") {
      series.forEach((s, k) => {
        let path = "";
        s.values.forEach((v, i) => {
          if (v === null) return;
          const [before, after] = [s.values[i - 1] ?? null, s.values[i + 1] ?? null];
          path += `${before === null ? "M" : "L"}${middle(i)},${y(v)}`;
          // A value between gaps has no line that would show it.
          if ((before === null && after === null) || i === s.values.length - 1) marks.append(svg("circle", { cx: middle(i), cy: y(v), r: 4, class: `fuellung punkt r${slots[k]}` }));
        });
        marks.prepend(svg("path", { d: path, class: `linie r${slots[k]}` }));
        if (named) marks.append(text(left + span + 9, y(s.values.at(-1)) + 4, "start", fitted(s.name, right - 10), s.name));
      });
    } else {
      const thick = Math.max(3, Math.min(24, (band * 0.8) / n - 2));
      series.forEach((s, k) => s.values.forEach((v, i) => {
        if (v === null) return;
        const [a, b] = [Math.min(y(0), y(v)), Math.max(y(0), y(v))];
        const x = middle(i) - (n * (thick + 2) - 2) / 2 + k * (thick + 2);
        marks.append(svg("path", { d: bar(x, a, thick, b - a, v < 0 ? "bottom" : "top"), class: `fuellung r${slots[k]}`, "data-reihe": k }));
      }));
    }
    place = (i) => {
      if (kind === "saeulen") return hover.replaceChildren(svg("rect", { x: middle(i) - band / 2, y: 0, width: band, height: height - 28 }));
      const dots = series.map((s, k) => [s.values[i], k]).filter(([v]) => v !== null);
      hover.replaceChildren(svg("line", { x1: middle(i), x2: middle(i), y1: 0, y2: height - 28 }),
        ...dots.map(([v, k]) => svg("circle", { cx: middle(i), cy: y(v), r: 5, class: `fuellung punkt r${slots[k]}` })));
    };
    at = (x) => (kind === "linien" ? Math.round((x - left) / band) : Math.floor((x - left) / band));
  }
  // Behind bars, but before lines, where the points belong on top.
  const image = svg("svg", { width, height, tabindex: 0, role: "img", "aria-label": `${plot.title}${plot.of ? ` nach ${plot.of}` : ""}. Mit den Pfeiltasten gehst du durch die Werte.${open ? " Die Eingabetaste filtert den Bericht danach." : ""}`, class: open ? "offen" : "" },
    back, ...(kind === "linien" ? [marks, hover] : [hover, marks]), ...(flat ? [axis] : []));
  image.pin = (place) => {
    if (flat) axis.setAttribute("transform", `translate(0 ${Math.min(0, place.scrollTop + place.clientHeight - height)})`);
  };
  let now = -1;
  // Where a finger has been already. The first touch shows the values, the second one opens them.
  let touched = -1;
  const go = (i, x, y, help) => {
    now = Math.max(0, Math.min(along.length - 1, i));
    place(now);
    if (x === undefined) hover.lastChild.scrollIntoView({ block: "nearest", inline: "nearest" });
    const box = hover.lastChild.getBoundingClientRect();
    showTip(plot, slots, now, x ?? box.right, y ?? box.top + 10, open && help);
  };
  const leave = () => { now = -1; hover.replaceChildren(); tip.hidden = true; };
  const under = (e) => {
    const box = image.getBoundingClientRect();
    return at(e.clientX - box.left, e.clientY - box.top);
  };
  image.addEventListener("pointermove", (e) => {
    if (e.pointerType !== "touch") go(under(e), e.clientX, e.clientY, "Klicken filtert den Bericht danach.");
  });
  image.addEventListener("pointerleave", (e) => { if (e.pointerType !== "touch") leave(); });
  image.addEventListener("blur", () => { touched = -1; leave(); });
  image.addEventListener("click", (e) => {
    const i = Math.max(0, Math.min(along.length - 1, under(e)));
    if (e.pointerType === "touch" && touched !== i) {
      touched = i;
      image.focus({ preventScroll: true });
      return go(i, e.clientX, e.clientY, "Noch einmal tippen filtert den Bericht danach.");
    }
    const mark = e.target.dataset.reihe;
    open?.([...plot.keys[i], ...(mark === undefined ? [] : series[mark].keys ?? [])]);
  });
  image.addEventListener("keydown", (e) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
    if (e.key === "Escape") leave();
    if (e.key === "Enter" && now >= 0) open?.(plot.keys[now]);
    if (!step) return;
    e.preventDefault();
    go(now < 0 ? 0 : now + step, undefined, undefined, "Die Eingabetaste filtert den Bericht danach.");
  });
  return image;
}

/** Which of its figures a tile shows, by `one`, and how far somebody has scrolled in its charts. */
const picked = new Map();
const scrolled = new Map();

/** The charts of a report. `page` is what colours are remembered for. With `one` more than two charts take turns. */
function chart(kind, page, r, { open, one } = {}) {
  const { plots, notes } = plotsOf(kind, r);
  const box = el("div", { className: "diagramme" });
  const turns = one !== undefined && plots.length > 2;
  const select = el("select", { className: "kennzahl", ariaLabel: "Kennzahl im Diagramm" }, ...plots.map((p) => el("option", { textContent: p.title })));
  if (turns) box.append(select);
  const drawings = plots.map((plot) => {
    const slots = coloursOf(JSON.stringify([page, plot.of]), plot.series.map((s) => s.name));
    const legend = el("ul", { className: "legende", hidden: plot.series.length < 2 },
      ...plot.series.map((s, k) => el("li", {}, el("i", { className: `${kind === "linien" ? "reihe" : "feld"} r${slots[k]}` }), s.name)));
    const place = el("div", { className: "flaeche" });
    place.addEventListener("scroll", () => {
      place.firstChild?.pin(place);
      tip.hidden = true;
      if (one !== undefined) scrolled.set(`${one} ${plot.title}`, place.scrollTop);
    });
    const figure = el("figure", {}, el("figcaption", { textContent: !turns && (plot.of || plot.series.length === 1) ? plot.title : "" }), legend, place);
    box.append(figure);
    return [plot, slots, place, figure];
  });
  if (turns) {
    const known = plots.findIndex((p) => p.title === picked.get(one));
    select.selectedIndex = Math.max(0, known);
    const show = () => drawings.forEach(([, , , figure], i) => { figure.hidden = i !== select.selectedIndex; });
    select.addEventListener("change", () => { picked.set(one, select.value); show(); });
    show();
  }
  box.append(...notes.map((n) => el("p", { className: "leise", textContent: n })));
  let width = 0;
  // Called once it is on the page, too.
  new ResizeObserver(() => {
    const room = drawings.find(([, , , figure]) => !figure.hidden)?.[2].clientWidth;
    if (!room || Math.abs(room - width) < 2) return;
    width = room;
    tip.hidden = true;
    for (const [plot, slots, place] of drawings) {
      place.replaceChildren(draw(kind, plot, slots, width, open));
      place.scrollTop = scrolled.get(`${one} ${plot.title}`) ?? 0;
      place.firstChild.pin(place);
    }
  }).observe(box);
  return box;
}
