// The two marks of the roadmap board: a feature (a roadmap idea) and a story (a ticket).
export function FeatureIcon() {
  return (
    <svg className="rm-icon rm-icon-feature" viewBox="0 0 16 16" aria-label="Feature" role="img">
      <path d="M8 1.5 14 5 8 8.5 2 5Z" fill="currentColor" />
      <path d="M2 8l6 3.5L14 8M2 11l6 3.5 6-3.5" fill="none" stroke="currentColor" strokeWidth="1.4" />
    </svg>
  );
}

export function StoryIcon() {
  return (
    <svg className="rm-icon rm-icon-story" viewBox="0 0 16 16" aria-label="Story" role="img">
      <path d="M3.5 1.5h6l3 3v10h-9z" fill="none" stroke="currentColor" strokeWidth="1.4" />
      <path d="M5.5 8h5M5.5 10.5h5M5.5 5.5h2.5" stroke="currentColor" strokeWidth="1.3" />
    </svg>
  );
}
