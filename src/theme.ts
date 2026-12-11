// The values xterm and Recharts need as plain hex strings: they cannot read CSS variables.
// `bg`, `text` and `text2` mirror `--bg`, `--text` and `--text-2` in App.css's :root (a test pins that).
export const THEME: {
  bg: string;
  text: string;
  text2: string;
  termBg: string;
  grid: string;
  tooltipBg: string;
  line: string;
} = {
  bg: "#141210",
  text: "#f2f2f4",
  text2: "#c6c8ce",
  termBg: "#0e0d0b", // --bg darkened about 30%
  grid: "#2a2825",
  tooltipBg: "#1e1c1a",
  line: "#3a3835",
};
