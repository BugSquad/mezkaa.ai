import { Fragment } from "react";
import { rowText, stageBlocks } from "./roadmap";
import type { Generation } from "../types";

interface Props {
  generation: Generation;
  /** The running rows' latest display lines, by row index. */
  lines: [number, string][];
}

/** The three stage blocks of a generation (spec §10.2): each row's label, its state and, while it
 *  runs, its live line cut to one line. */
export default function Progress({ generation, lines }: Props) {
  const blocks = stageBlocks(generation, lines);
  return (
    <div className="rm-progress">
      {blocks.map((b, i) => (
        <section className="rm-stage" key={b.stage}>
          <div className="rm-stage-head">
            <h2><span className="rm-stage-n">{i + 1}</span>{b.title}</h2>
            <span className="muted">{b.summary}</span>
          </div>
          {b.rows.length > 0 && (
            <div className="rm-rows">
              {b.rows.map((r, j) => {
                // A component's name only on its first row, as in the sketch.
                const first = j === 0 || b.rows[j - 1].component !== r.component;
                const live = r.state.state === "running" ? r.line : null;
                const tone = r.state.state === "failed" ? "bad" : r.state.state === "done" || r.state.state === "reused" ? "ok" : "muted";
                return (
                  <Fragment key={`${r.component}:${r.label}:${j}`}>
                    <span>{first ? r.component : ""}</span>
                    <span>{r.label}</span>
                    <span className="rm-state">
                      <span className={`rm-state-text ${tone}`}>{rowText(r)}</span>
                      {live !== null && <span className="rm-live" title={live}>{live}</span>}
                    </span>
                  </Fragment>
                );
              })}
            </div>
          )}
        </section>
      ))}
    </div>
  );
}
