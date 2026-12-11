import { Component, type ErrorInfo, type ReactNode } from "react";

interface Props {
  children: ReactNode;
}

interface State {
  error: Error | null;
}

/**
 * Catches render/lifecycle errors in the wrapped subtree so a single crashing
 * view shows an inline message instead of unmounting the whole app (the blank
 * white screen). Wrap with a `key` that changes on navigation (e.g. the view
 * id) so switching views clears a prior error automatically.
 */
export default class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    // Keep the full detail in the devtools console for debugging.
    console.error("Uncaught error in view:", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (error) {
      return (
        <div className="error-boundary" role="alert">
          <h2>Something went wrong in this view</h2>
          <p className="muted">
            The rest of the app is still usable — switch views, or try again.
          </p>
          <pre className="error-boundary-detail">{error.message}</pre>
          <button className="primary" onClick={() => this.setState({ error: null })}>
            Try again
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}
