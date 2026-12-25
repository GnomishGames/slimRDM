import { SessionLayout } from "../../utils/sessionSnapshot";

interface Props {
  layout: SessionLayout;
  onRestore: () => void;
  onDiscard: () => void;
}

export function RestoreSessionsModal({ layout, onRestore, onDiscard }: Props) {
  const count = layout.sessions.length;

  // No backdrop or Escape dismissal: discarding deletes the saved sessions.
  return (
    <div className="modal-backdrop">
      <div className="modal" role="dialog" aria-modal="true" aria-labelledby="restore-title">
        <div className="modal-header">
          <span className="modal-title" id="restore-title">
            Restore {count} {count === 1 ? "session" : "sessions"}?
          </span>
        </div>
        <div className="modal-body">
          <ul className="restore-list">
            {layout.sessions.map((s) => <li key={s.id}>{s.connection.label}</li>)}
          </ul>
          <p className="settings-help-text">
            Each tab reconnects when you open it. Claude conversations resume where
            they left off; other startup commands run again.
          </p>
          <div className="modal-actions">
            <button className="btn btn--ghost" onClick={onDiscard}>Discard</button>
            <button className="btn btn--primary" onClick={onRestore} autoFocus>Restore</button>
          </div>
        </div>
      </div>
    </div>
  );
}
