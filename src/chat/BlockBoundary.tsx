import { Component, type ReactNode } from "react";

type Props = { source: string; children: ReactNode };

// Wraps one block of a reply: a block that throws while rendering must not take the reply down.
export default class BlockBoundary extends Component<Props, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown) {
    console.error("Reply block failed to render", error);
  }

  componentDidUpdate(prev: Props) {
    if (this.state.failed && prev.source !== this.props.source) this.setState({ failed: false });
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div className="chat-error-card">
        <strong>Could not show this part</strong>
        <details>
          <summary>Source</summary>
          <pre>{this.props.source}</pre>
        </details>
      </div>
    );
  }
}
