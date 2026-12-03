// Clips: every clip in the project, with launch and stop for Session clips and the notes as
// JSON to edit. The native app has the full piano roll; this is the same data, simply shown.

import { h } from "../widgets.js";

export default function clips(el, ctx) {
  const { client } = ctx;
  const fail = (e) => ctx.toast(e.message);
  const list = h("div", { class: "clip-list" });
  el.append(list);

  async function draw() {
    let launched = {};
    try {
      launched = await client.get("/launched");
    } catch {}
    const all = Object.entries(client.state.project.clips ?? {});
    list.replaceChildren(
      ...(all.length
        ? all.map(([id, c]) => {
            const playing = c.scene != null && launched[c.node]?.playing === c.scene;
            const where = c.scene != null ? `slot ${c.scene + 1}` : `bar ${Math.floor((c.start_beats ?? 0) / 4) + 1}`;
            return h(
              "div",
              { class: "row" },
              c.scene != null
                ? h("button", { title: "Launch on the next bar", onclick: () => client.set(`/launched/${c.node}`, playing ? null : c.scene).then(draw, fail) }, playing ? "■" : "▶")
                : null,
              h("strong", {}, c.name || id),
              h("span", { class: "muted" }, ` ${c.node} · ${where} · ${c.length_beats} beats · ${c.notes?.length ?? 0} notes `),
              h("button", { onclick: () => ctx.editJson(`/clips/${id}/notes`) }, "Notes"),
              h("button", { onclick: () => client.set(`/clips/${id}`, null).catch(fail) }, "✕"),
            );
          })
        : [h("div", { class: "empty" }, "No clips yet. Make them in the native app, or set /clips/<id>.")]),
    );
  }
  draw();
  return { update: (msg) => (msg.type !== "tick" || Object.keys(client.state.project.clips ?? {}).length) && draw() };
}
