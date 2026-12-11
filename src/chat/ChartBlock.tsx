import { memo, useCallback, useMemo, useState } from "react";
import { Bar, BarChart, CartesianGrid, Cell, Legend, Line, LineChart, Pie, PieChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { XAxisTickContentProps } from "recharts";
import { THEME } from "../theme";
import { axisPlan, chartRows, parseChart, wrapLabel } from "./chartSpec";

const slot = (i: number) => `var(--chart-${(i % 8) + 1})`;

function ChartBlock({ source, done }: { source: string; done: boolean }) {
  const parsed = useMemo(() => (done ? parseChart(source) : null), [source, done]);
  const rows = useMemo(() => (parsed && parsed.ok ? chartRows(parsed.spec) : []), [parsed]);
  const [width, setWidth] = useState(0);
  const labels = parsed && parsed.ok ? parsed.spec.labels : null;
  const plan = useMemo(() => axisPlan(labels ?? [], width - 70), [labels, width]);
  const { mode, maxChars } = plan;
  const onResize = useCallback((w: number) => setWidth(Math.round(w)), []);
  const tick = useCallback(
    ({ x, y, payload }: XAxisTickContentProps) => {
      const full = String(payload.value);
      const lines = wrapLabel(full, maxChars, mode === "wrap" ? 3 : 1);
      const slanted = mode !== "wrap";
      const ty = Number(y) + 12;
      return (
        <text
          x={x}
          y={ty}
          fill={THEME.text2}
          fontSize={12}
          textAnchor={slanted ? "end" : "middle"}
          transform={slanted ? `rotate(-40 ${x} ${ty})` : undefined}
        >
          <title>{full}</title>
          {lines.map((l, i) => (
            <tspan key={i} x={x} dy={i === 0 ? 0 : 14}>
              {l}
            </tspan>
          ))}
        </text>
      );
    },
    [mode, maxChars],
  );
  if (!parsed) return <p className="chat-quiet">Drawing chart…</p>;
  if (!parsed.ok) {
    return (
      <div className="chat-error-card">
        <strong>Could not draw this chart</strong>
        <p>{parsed.reason}</p>
        <details>
          <summary>Source</summary>
          <pre>{source}</pre>
        </details>
      </div>
    );
  }
  const { spec } = parsed;
  const colour = (i: number) => spec.datasets[i]?.color ?? slot(i);
  const axis = { stroke: THEME.text2, fontSize: 12 };
  const tip = {
    contentStyle: { background: THEME.tooltipBg, border: `1px solid ${THEME.line}`, borderRadius: 10, color: THEME.text },
    labelStyle: { color: THEME.text },
  };

  let chart;
  if (spec.chart_type === "pie") {
    const d = spec.datasets[0];
    const slices = rows.map((r) => ({ name: String(r.label), value: Number(r[d.label]) }));
    chart = (
      <PieChart>
        <Pie isAnimationActive={false} data={slices} dataKey="value" nameKey="name" outerRadius="80%" stroke={THEME.line}>
          {slices.map((_, i) => (
            <Cell key={i} fill={d.color && i === 0 ? d.color : slot(i)} />
          ))}
        </Pie>
        <Tooltip {...tip} />
        <Legend />
      </PieChart>
    );
  } else if (spec.chart_type === "bar") {
    chart = (
      <BarChart data={rows}>
        <CartesianGrid stroke={THEME.grid} strokeDasharray="3 3" />
        <XAxis dataKey="label" {...axis} interval={mode === "thin" ? "preserveStartEnd" : 0} height={plan.height} tick={tick} />
        <YAxis {...axis} />
        <Tooltip {...tip} />
        {spec.datasets.length > 1 && <Legend />}
        {spec.datasets.map((d, i) => (
          <Bar isAnimationActive={false} key={d.label + i} dataKey={d.label} fill={colour(i)} />
        ))}
      </BarChart>
    );
  } else {
    chart = (
      <LineChart data={rows}>
        <CartesianGrid stroke={THEME.grid} strokeDasharray="3 3" />
        <XAxis dataKey="label" {...axis} interval={mode === "thin" ? "preserveStartEnd" : 0} height={plan.height} tick={tick} />
        <YAxis {...axis} />
        <Tooltip {...tip} />
        {spec.datasets.length > 1 && <Legend />}
        {spec.datasets.map((d, i) => (
          <Line isAnimationActive={false} key={d.label + i} type="monotone" dataKey={d.label} stroke={colour(i)} strokeWidth={2} dot={false} />
        ))}
      </LineChart>
    );
  }

  return (
    <figure className="chat-chart">
      {spec.title && <figcaption>{spec.title}</figcaption>}
      <ResponsiveContainer width="100%" height={230 + plan.height} onResize={onResize}>
        {chart}
      </ResponsiveContainer>
    </figure>
  );
}

export default memo(ChartBlock);
