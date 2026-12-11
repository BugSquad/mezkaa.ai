import { useEffect, useRef } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { THEME } from "../theme";

interface Props { lines: string[]; }

export default function TranscriptTerminal({ lines }: Props) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const writtenRef = useRef(0);

  useEffect(() => {
    if (!hostRef.current) return;
    const term = new Terminal({ convertEol: true, fontSize: 12, theme: { background: THEME.termBg, foreground: THEME.text } });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(hostRef.current);
    fit.fit();
    termRef.current = term;
    fitRef.current = fit;
    // Refit on any host size change — window resize, sidebar drag, AND the
    // 0×0 → visible transition when the Terminal view is shown again after a
    // switch to Kanban (the view is hidden with display:none, not unmounted).
    // Without refitting on show, a re-shown terminal keeps a stale fit and can
    // render blank until the next resize.
    const ro = new ResizeObserver(() => { try { fit.fit(); } catch { /* not laid out */ } });
    ro.observe(hostRef.current);
    return () => { ro.disconnect(); term.dispose(); termRef.current = null; };
  }, []);

  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    if (lines.length < writtenRef.current) { term.clear(); writtenRef.current = 0; }
    for (let i = writtenRef.current; i < lines.length; i++) term.writeln(lines[i]);
    writtenRef.current = lines.length;
  }, [lines]);

  return <div ref={hostRef} style={{ width: "100%", height: "100%" }} />;
}
