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
    const host = hostRef.current;
    // Fit only at a real size: xterm measures 0 or 1 columns in a hidden or zero-size host.
    const fitNow = () => {
      if (host.clientWidth === 0 || host.clientHeight === 0) return;
      try { fit.fit(); } catch { /* not laid out */ }
    };
    fitNow();
    termRef.current = term;
    fitRef.current = fit;
    // Refit on any host size change, including the 0×0 → visible transition when the
    // Agents view is shown again (it is hidden with CSS, not unmounted). Also once after
    // the first frame, in case the host had no size at mount.
    const ro = new ResizeObserver(fitNow);
    ro.observe(host);
    const raf = requestAnimationFrame(fitNow);
    return () => { cancelAnimationFrame(raf); ro.disconnect(); term.dispose(); termRef.current = null; };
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
