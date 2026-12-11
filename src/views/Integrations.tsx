import { useState } from "react";
import { PLATFORMS, CATEGORIES, type Platform } from "./integrations/registry";
import { PlatformIcon } from "./integrations/icons";
import TrelloIntegration from "./integrations/TrelloIntegration";
import CredentialIntegration from "./integrations/CredentialIntegration";

export default function Integrations() {
  const [selected, setSelected] = useState<Platform | null>(null);

  if (selected) {
    return (
      <div className="integrations-view">
        <button className="side-btn" onClick={() => setSelected(null)}>← Integrations</button>
        {selected.kind === "trello" ? (
          <TrelloIntegration />
        ) : (
          <CredentialIntegration platform={selected} />
        )}
      </div>
    );
  }

  return (
    <div className="integrations-view">
      {CATEGORIES.map((cat) => (
        <section key={cat} className="integration-category">
          <h3>{cat}</h3>
          <div className="integration-grid">
            {PLATFORMS.filter((pl) => pl.category === cat).map((pl) => (
              <button key={pl.id} className="integration-tile" onClick={() => setSelected(pl)}>
                <PlatformIcon id={pl.id} size={22} />
                <span className="integration-tile-name">{pl.name}</span>
              </button>
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}
