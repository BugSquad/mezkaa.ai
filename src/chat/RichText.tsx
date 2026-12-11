import { Children, isValidElement, memo, type ComponentProps, type ReactNode } from "react";
import Markdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeHighlight from "rehype-highlight";
import { openUrl } from "@tauri-apps/plugin-opener";
import CodeBlock from "./CodeBlock";

function textOf(node: ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (isValidElement(node)) return textOf((node.props as { children?: ReactNode }).children);
  return "";
}

const components: Components = {
  // A link opens in the browser on a plain click; no click navigates the webview
  // (a middle or modified click opens nothing).
  a({ href, children }) {
    return (
      <a
        href={href}
        onClick={(e) => {
          e.preventDefault();
          if (href && /^(https?:|mailto:)/i.test(href)) void openUrl(href).catch(() => {});
        }}
        onAuxClick={(e) => e.preventDefault()}
      >
        {children}
      </a>
    );
  },
  // A reply never loads an image: an <img> would fetch its address with no click.
  // Only the alt text shows; the address is not in the DOM. The content security
  // policy in index.html blocks remote images too; this is the layer above it.
  img({ alt }) {
    return <span className="chat-quiet">{alt ? `[image: ${alt}]` : "[image]"}</span>;
  },
  table({ children }) {
    return (
      <div className="chat-table-wrap">
        <table>{children}</table>
      </div>
    );
  },
  pre({ children }) {
    const code = Children.toArray(children).find(isValidElement);
    const props = (code?.props ?? {}) as { className?: string; children?: ReactNode };
    const language = /language-([\w-]+)/.exec(props.className ?? "")?.[1] ?? "";
    return (
      <CodeBlock language={language} text={textOf(props.children).replace(/\n$/, "")}>
        {code}
      </CodeBlock>
    );
  },
};

// Stable plugin lists, so a streamed token does not hand react-markdown fresh options.
const remarkPlugins = [remarkGfm];
const rehypePlugins: NonNullable<ComponentProps<typeof Markdown>["rehypePlugins"]> = [[rehypeHighlight, { detect: false }]];

// Markdown with GFM and highlighting. No raw-HTML plugin: HTML in a reply shows as text.
// Keep it that way: raw HTML could load remote images, fonts or frames.
function RichText({ text }: { text: string }) {
  return (
    <div className="chat-rich">
      <Markdown remarkPlugins={remarkPlugins} rehypePlugins={rehypePlugins} components={components}>
        {text}
      </Markdown>
    </div>
  );
}

export default memo(RichText);
