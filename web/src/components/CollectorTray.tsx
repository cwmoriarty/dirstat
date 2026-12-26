import React, { useEffect, useId, useRef, useState } from 'react';
import { Trash2, X } from 'lucide-react';
import type { CollectedItem, CollectorAction, CollectorOutcome, ProductProfile } from '../types';
import { formatBytes, remediateCollector } from '../api/client';

interface CollectorTrayProps {
  items: CollectedItem[];
  product: ProductProfile;
  onRemoveItem: (path: string) => void;
  onClearAll: () => void;
  onCompleted: (removedPaths: string[]) => void;
}

export const CollectorTray: React.FC<CollectorTrayProps> = ({
  items,
  product,
  onRemoveItem,
  onClearAll,
  onCompleted,
}) => {
  const [action, setAction] = useState<CollectorAction>('trash');
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<CollectorOutcome | null>(null);
  const [result, setResult] = useState<CollectorOutcome | null>(null);
  const [error, setError] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const onClose = () => {
      // Reset returnValue so stale button values never leak across modal openings.
      dialog.returnValue = '';
    };
    dialog.addEventListener('close', onClose);
    return () => dialog.removeEventListener('close', onClose);
  }, []);

  if (items.length === 0) {
    return null;
  }

  const totalBytes = items.reduce((acc, it) => acc + it.size, 0);

  const openModal = () => {
    setPreview(null);
    setResult(null);
    setError(null);
    dialogRef.current?.showModal();
  };

  const closeModal = () => {
    dialogRef.current?.close('cancel');
  };

  const runDryPreview = async () => {
    setBusy(true);
    setError(null);
    try {
      const out = await remediateCollector(
        items.map((i) => i.path),
        action,
        true,
      );
      setPreview(out);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : 'Preview failed');
    } finally {
      setBusy(false);
    }
  };

  const runExecute = async () => {
    setBusy(true);
    setError(null);
    try {
      const out = await remediateCollector(
        items.map((i) => i.path),
        action,
        false,
      );
      setResult(out);
      const removed = out.results.filter((r) => r.succeeded).map((r) => r.path);
      if (removed.length > 0) {
        onCompleted(removed);
      }
      if (out.failed === 0) {
        dialogRef.current?.close('done');
      }
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : 'Cleanup failed');
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <div className="collector-tray" role="region" aria-label="Collector cleanup tray">
        <div className="collector-tray-summary">
          <Trash2 size={15} strokeWidth={1.75} aria-hidden="true" />
          <strong>Collector</strong>
          <span className="tabular">
            {items.length} {items.length === 1 ? 'item' : 'items'} · {formatBytes(totalBytes)}
          </span>
        </div>

        <div className="collector-tray-chips">
          {items.slice(0, 6).map((item) => (
            <span key={item.path} className="collector-chip" title={item.path}>
              <span className="collector-chip-name">{item.name}</span>
              <span className="tabular text-muted">{formatBytes(item.size)}</span>
              <button
                type="button"
                className="collector-chip-remove"
                onClick={() => onRemoveItem(item.path)}
                aria-label={`Remove ${item.name}`}
              >
                <X size={11} strokeWidth={1.75} />
              </button>
            </span>
          ))}
          {items.length > 6 && (
            <span className="text-muted tabular" style={{ fontSize: '12px' }}>
              +{items.length - 6} more
            </span>
          )}
        </div>

        <div className="collector-tray-actions">
          <button type="button" className="dsm-btn dsm-btn-sm" onClick={onClearAll}>
            Clear
          </button>
          <button type="button" className="dsm-btn dsm-btn-sm dsm-btn-primary" onClick={openModal}>
            <Trash2 size={13} strokeWidth={1.75} />
            <span>Clean up</span>
          </button>
        </div>
      </div>

      <dialog ref={dialogRef} className="collector-dialog" aria-labelledby={titleId}>
        <div className="collector-dialog-inner">
          <h1 id={titleId} className="collector-dialog-title">
            Clean up {items.length} {items.length === 1 ? 'item' : 'items'} ({formatBytes(totalBytes)})
          </h1>

          <div className="collector-action-row">
            <label className="collector-radio">
              <input
                type="radio"
                name="collector-action"
                checked={action === 'trash'}
                onChange={() => {
                  setAction('trash');
                  setPreview(null);
                }}
              />
              <span>Move to {product.trash_label}</span>
            </label>
            <label className="collector-radio">
              <input
                type="radio"
                name="collector-action"
                checked={action === 'delete'}
                onChange={() => {
                  setAction('delete');
                  setPreview(null);
                }}
              />
              <span>Delete permanently</span>
            </label>
          </div>

          <div className="collector-modal-list">
            {items.map((it) => (
              <div key={it.path} className="collector-modal-row">
                <span className="mono" title={it.path}>{it.path}</span>
                <span className="tabular text-muted">{formatBytes(it.size)}</span>
              </div>
            ))}
          </div>

          {preview && (
            <div className="collector-preview-box">
              <strong>Dry-run check:</strong> {preview.succeeded} ready, {preview.failed} blocked ·{' '}
              <span className="tabular">{formatBytes(preview.freed_bytes)}</span> reclaimable
              {preview.results.some((r) => r.error) && (
                <ul className="collector-err-list">
                  {preview.results
                    .filter((r) => r.error)
                    .map((r) => (
                      <li key={r.path} className="mono">
                        {r.path}: {r.error}
                      </li>
                    ))}
                </ul>
              )}
            </div>
          )}

          {result && (
            <div className="collector-preview-box">
              <strong>Completed:</strong> {result.succeeded} cleaned, {result.failed} failed ·{' '}
              <span className="tabular">{formatBytes(result.freed_bytes)}</span> freed
            </div>
          )}

          {error && (
            <div className="app-banner app-banner-error" role="alert">
              <span>{error}</span>
            </div>
          )}

          <div className="collector-dialog-footer">
            <button
              type="button"
              className="dsm-btn"
              autoFocus
              disabled={busy}
              onClick={closeModal}
            >
              Cancel
            </button>
            <button
              type="button"
              className="dsm-btn"
              disabled={busy}
              onClick={runDryPreview}
            >
              {busy ? 'Checking…' : 'Preview'}
            </button>
            <button
              type="button"
              className={`dsm-btn ${action === 'delete' ? 'dsm-btn-danger' : 'dsm-btn-primary'}`}
              disabled={busy}
              onClick={runExecute}
            >
              {busy
                ? 'Running…'
                : action === 'trash'
                  ? `Move to ${product.trash_label}`
                  : 'Delete permanently'}
            </button>
          </div>
        </div>
      </dialog>
    </>
  );
};
