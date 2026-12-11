import { memo } from "react";
import "./chat.css";
import { splitReply } from "./blocks";
import BlockBoundary from "./BlockBoundary";
import ChartBlock from "./ChartBlock";
import MermaidBlock from "./MermaidBlock";
import RichText from "./RichText";

function ReplyView({ text, streaming }: { text: string; streaming: boolean }) {
  const blocks = splitReply(text, streaming);
  return (
    <>
      {blocks.map((b, i) => {
        switch (b.kind) {
          case "markdown":
            return (
              <BlockBoundary key={i} source={b.text}>
                <RichText text={b.text} />
              </BlockBoundary>
            );
          case "chart":
            return (
              <BlockBoundary key={i} source={b.source}>
                <ChartBlock source={b.source} done={b.done} />
              </BlockBoundary>
            );
          case "mermaid":
            return (
              <BlockBoundary key={i} source={b.source}>
                <MermaidBlock source={b.source} done={b.done} />
              </BlockBoundary>
            );
          case "pending-action":
            return (
              <BlockBoundary key={i} source="">
                <p className="chat-quiet">Asking Mezkaa…</p>
              </BlockBoundary>
            );
        }
      })}
    </>
  );
}

const Reply = memo(ReplyView);
export default Reply;
