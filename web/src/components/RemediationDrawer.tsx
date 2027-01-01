import React, { useEffect, useId, useMemo, useRef, useState } from 'react';
import { AlertTriangle, Eye, Play, X } from 'lucide-react';
import {
  DedupeMode,
  ProductProfile,
  RemediationAction,
  RemediationOp,
  RemediationOutcome,
  RemediationPlan,
} from '../types';
import { executeRemediation, formatBytes, planRemediation } from '../api/client';
import { isCloudSyncPath } from '../utils/treeOps';

interface RemediationDrawerProps {
  product: ProductProfile;
  mode?: DedupeMode;
  operations: RemediationOp[];
  scanRoot: string;
  onClearSelection: () => void;
  onExecuted: (action: RemediationAction, outcome: RemediationOutcome) => void;
}

function availableActions(product: ProductProfile): { key: RemediationAction; label: string }[] {
  const list: { key: RemediationAction; label: string }[] = [
    { key: 'recycle', label: `Move to ${product.trash_label}` },
  ];
  if (product.supports_reflink) {
    list.push({
      key: 'reflink',
      label: product.platform === 'synology' ? 'Reflink Btrfs extents' : 'Reflink (CoW)',
    });
  }
  list.push({ key: 'hardlink', label: 'Replace with hardlink' });
  list.push({ key: 'delete', label: 'Permanent delete' });
  return list;
}

export const RemediationDrawer: React.FC<RemediationDrawerProps> = ({
  product,
  mode,
  operations,
  scanRoot,
  onClearSelection,
  onExecuted,
}) => {
  const actionOptions = useMemo(() => availableActions(product), [product]);
  const isSynology = product.platform === 'synology';
  const [action, setAction] = useState<RemediationAction>('recycle');
  const [confirmPermanent, setConfirmPermanent] = useState(false);
  const [createRecycleIfMissing, setCreateRecycleIfMissing] = useState(false);

  const [plan, setPlan] = useState<RemediationPlan | null>(null);
  const [planning, setPlanning] = useState(false);
  const [planError, setPlanError] = useState<string | null>(null);

  const [executing, setExecuting] = useState(false);
  const [execError, setExecError] = useState<string | null>(null);
  const [execOutcome, setExecOutcome] = useState<RemediationOutcome | null>(null);
  const [dryRunOutcome, setDryRunOutcome] = useState<RemediationOutcome | null>(null);

  const dryRunDialogRef = useRef<HTMLDialogElement | null>(null);
  const dryRunCloseBtnRef = useRef<HTMLButtonElement | null>(null);
  const dryRunBackdropDownRef = useRef(false);

  const confirmDialogRef = useRef<HTMLDialogElement | null>(null);
  const confirmCancelBtnRef = useRef<HTMLButtonElement | null>(null);
  const confirmBackdropDownRef = useRef(false);
  const confirmTitleId = useId();
  const dryRunTitleId = useId();

  useEffect(() => {
    const dlg = dryRunDialogRef.current;
    if (!dlg) return;
    const onClose = () => {
      dlg.returnValue = '';
    };
    dlg.addEventListener('close', onClose);
    return () => dlg.removeEventListener('close', onClose);
  }, []);

  useEffect(() => {
    const dlg = confirmDialogRef.current;
    if (!dlg) return;
    const onClose = () => {
      dlg.returnValue = '';
    };
    dlg.addEventListener('close', onClose);
    return () => dlg.removeEventListener('close', onClose);
  }, []);

  const totalTargets = useMemo(
    () => operations.reduce((sum, op) => sum + op.target_paths.length, 0),
    [operations],
  );

  const cloudSyncCount = useMemo(
    () =>
      operations.reduce(
        (sum, op) => sum + op.target_paths.filter((p) => isCloudSyncPath(p)).length,
        0,
      ),
    [operations],
  );

  useEffect(() => {
    if (action !== 'delete') {
      setConfirmPermanent(false);
    }
  }, [action]);

  useEffect(() => {
    if (operations.length === 0 || totalTargets === 0) {
      setPlan(null);
      setPlanError(null);
      return;
    }

    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      setPlanning(true);
      setPlanError(null);
      planRemediation(
        {
          action,
          mode,
          dry_run: true,
          confirm_permanent: false,
          create_recycle_if_missing: createRecycleIfMissing,
          scan_root: scanRoot,
          operations,
        },
        controller.signal,
      )
        .then((res) => {
          if (!controller.signal.aborted) {
            setPlan(res);
          }
        })
        .catch((err: unknown) => {
          if (controller.signal.aborted) return;
          if (err instanceof DOMException && err.name === 'AbortError') return;
          setPlan(null);
          setPlanError(err instanceof Error ? err.message : 'Failed to plan remediation');
        })
        .finally(() => {
          if (!controller.signal.aborted) {
            setPlanning(false);
          }
        });
    }, 150);

    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [operations, totalTargets, action, mode, createRecycleIfMissing, scanRoot]);

  if (totalTargets === 0) return null;

  const activeActionLabel = actionOptions.find((o) => o.key === action)?.label || action;

  const handleDryRun = async () => {
    setExecuting(true);
    setExecError(null);
    try {
      const outcome = await executeRemediation({
        action,
        mode,
        dry_run: true,
        confirm_permanent: action === 'delete' ? confirmPermanent : false,
        create_recycle_if_missing: createRecycleIfMissing,
        scan_root: scanRoot,
        operations,
      });
      setDryRunOutcome(outcome);
      dryRunDialogRef.current?.showModal();
      dryRunCloseBtnRef.current?.focus();
    } catch (err: unknown) {
      setExecError(err instanceof Error ? err.message : 'Dry run failed');
    } finally {
      setExecuting(false);
    }
  };

  const handleOpenConfirm = () => {
    if (action === 'delete' && !confirmPermanent) return;
    setExecError(null);
    setExecOutcome(null);
    confirmDialogRef.current?.showModal();
    confirmCancelBtnRef.current?.focus();
  };

  const handleConfirmExecute = async () => {
    if (action === 'delete' && !confirmPermanent) return;
    setExecuting(true);
    setExecError(null);
    try {
      const outcome = await executeRemediation({
        action,
        mode,
        dry_run: false,
        confirm_permanent: action === 'delete' ? confirmPermanent : false,
        create_recycle_if_missing: createRecycleIfMissing,
        scan_root: scanRoot,
        operations,
      });
      onExecuted(action, outcome);
      if (outcome.failed > 0) {
        setExecOutcome(outcome);
      } else {
        setExecOutcome(null);
        confirmDialogRef.current?.close('done');
      }
    } catch (err: unknown) {
      setExecError(err instanceof Error ? err.message : 'Remediation failed');
    } finally {
      setExecuting(false);
    }
  };

  const canExecute =
    !planning &&
    !executing &&
    Boolean(plan && plan.eligible_count > 0) &&
    (action !== 'delete' || confirmPermanent);

  const notReadyCount = dryRunOutcome
    ? dryRunOutcome.results.filter((r) => !r.succeeded).length
    : 0;

  const failedItems = execOutcome
    ? execOutcome.results.filter((r) => !r.succeeded || r.error)
    : [];

  return (
    <>
      <aside className="remediation-drawer" aria-label="Remediation plan">
        <div className="remediation-drawer-main">
          <div className="remediation-summary">
            <div className="remediation-count">
              <strong>
                {totalTargets} {totalTargets === 1 ? 'target' : 'targets'}
              </strong>
              <span className="text-muted">
                in {operations.length} {operations.length === 1 ? 'group' : 'groups'}
              </span>
              <button
                type="button"
                className="dsm-btn dsm-btn-sm"
                onClick={onClearSelection}
                disabled={executing}
              >
                <X size={12} strokeWidth={1.75} aria-hidden="true" />
                <span>Clear</span>
              </button>
            </div>

            {plan && (
              <div className="remediation-metrics tabular">
                <div className="remediation-metric">
                  <span className="text-muted">Apparent saved</span>
                  <strong>{formatBytes(plan.apparent_bytes)}</strong>
                </div>
                <div className="remediation-metric">
                  <span className="text-muted">Physical freed</span>
                  <strong className={plan.physical_freed_bytes > 0 ? 'text-positive' : ''}>
                    {formatBytes(plan.physical_freed_bytes)}
                  </strong>
                </div>
                <div className="remediation-metric">
                  <span className="text-muted">Eligible</span>
                  <strong>
                    {plan.eligible_count}/{totalTargets}
                  </strong>
                </div>
              </div>
            )}
          </div>

          <div className="remediation-controls">
            <select
              className="dsm-select"
              aria-label="Remediation action"
              value={action}
              onChange={(e) => setAction(e.target.value as RemediationAction)}
              disabled={executing}
            >
              {actionOptions.map(({ key, label }) => (
                <option key={key} value={key}>
                  {label}
                </option>
              ))}
            </select>

            {action === 'recycle' && isSynology && (
              <label className="dsm-check-label">
                <input
                  type="checkbox"
                  checked={createRecycleIfMissing}
                  onChange={(e) => setCreateRecycleIfMissing(e.target.checked)}
                  disabled={executing}
                />
                <span>Create #recycle if missing</span>
              </label>
            )}

            {action === 'delete' && (
              <label className="dsm-check-label text-danger">
                <input
                  type="checkbox"
                  checked={confirmPermanent}
                  onChange={(e) => setConfirmPermanent(e.target.checked)}
                  disabled={executing}
                />
                <span>Confirm permanent delete</span>
              </label>
            )}

            <button
              type="button"
              className="dsm-btn"
              onClick={handleDryRun}
              disabled={planning || executing}
            >
              <Eye size={14} strokeWidth={1.75} aria-hidden="true" />
              <span>Dry run</span>
            </button>

            <button
              type="button"
              className={`dsm-btn ${action === 'delete' ? 'dsm-btn-danger' : 'dsm-btn-primary'}`}
              onClick={handleOpenConfirm}
              disabled={!canExecute}
            >
              <Play size={14} strokeWidth={1.75} aria-hidden="true" />
              <span>{executing ? 'Running' : 'Execute'}</span>
            </button>
          </div>
        </div>

        {(planning ||
          planError ||
          execError ||
          (cloudSyncCount > 0 && (action === 'recycle' || action === 'delete')) ||
          (plan && (plan.pinned_bytes > 0 || plan.warnings.length > 0))) && (
          <div className="remediation-notices">
            {cloudSyncCount > 0 && (action === 'recycle' || action === 'delete') && (
              <span className="remediation-notice text-warn">
                <AlertTriangle size={13} strokeWidth={1.75} aria-hidden="true" />
                <span>
                  {cloudSyncCount} {cloudSyncCount === 1 ? 'target is' : 'targets are'} inside a cloud-synced folder. Removing them also deletes synced copies in cloud storage.
                </span>
              </span>
            )}
            {planning && <span className="text-muted">Calculating physical space freed…</span>}
            {plan && plan.pinned_bytes > 0 && (
              <span className="remediation-notice text-warn">
                <AlertTriangle size={13} strokeWidth={1.75} aria-hidden="true" />
                <span>
                  {formatBytes(plan.pinned_bytes)} pinned by snapshots or shared extents.
                </span>
              </span>
            )}
            {plan?.warnings.map((w, idx) => (
              <span key={idx} className="remediation-notice text-warn">
                <AlertTriangle size={13} strokeWidth={1.75} aria-hidden="true" />
                <span>{w}</span>
              </span>
            ))}
            {planError && <span className="text-danger">{planError}</span>}
            {execError && <span className="text-danger">{execError}</span>}
          </div>
        )}
      </aside>

      {/* Bulk remediation confirmation modal */}
      <dialog
        ref={confirmDialogRef}
        aria-labelledby={confirmTitleId}
        className="dsm-dialog dsm-dialog-compact"
        {...({ closedby: executing ? 'none' : 'any' } as Record<string, string>)}
        onCancel={(e) => {
          if (executing) e.preventDefault();
        }}
        onPointerDown={(e) => {
          const dlg = confirmDialogRef.current;
          if (!dlg || executing) {
            confirmBackdropDownRef.current = false;
            return;
          }
          const r = dlg.getBoundingClientRect();
          confirmBackdropDownRef.current =
            e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
        }}
        onPointerUp={(e) => {
          const dlg = confirmDialogRef.current;
          if (!dlg || executing) {
            confirmBackdropDownRef.current = false;
            return;
          }
          const r = dlg.getBoundingClientRect();
          const outside =
            e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
          if (confirmBackdropDownRef.current && outside && !('closedBy' in HTMLDialogElement.prototype)) {
            dlg.close('cancel');
          }
          confirmBackdropDownRef.current = false;
        }}
      >
        <div className="dsm-dialog-head">
          <h1 id={confirmTitleId} className="dsm-dialog-title">
            Confirm {activeActionLabel}
          </h1>
        </div>

        <div className="dsm-dialog-body" style={{ display: 'flex', flexDirection: 'column', gap: '12px' }}>
          <div className="summary-list">
            <div className="summary-row">
              <span>Action</span>
              <strong>{activeActionLabel}</strong>
            </div>
            <div className="summary-row">
              <span>Items</span>
              <strong className="tabular">
                {plan ? `${plan.eligible_count} of ${totalTargets}` : totalTargets}
              </strong>
            </div>
            {plan && (
              <>
                <div className="summary-row">
                  <span>Apparent saved</span>
                  <strong className="tabular">{formatBytes(plan.apparent_bytes)}</strong>
                </div>
                <div className="summary-row">
                  <span>Physical freed</span>
                  <strong className="tabular text-positive">
                    {formatBytes(plan.physical_freed_bytes)}
                  </strong>
                </div>
              </>
            )}
          </div>

          {cloudSyncCount > 0 && (action === 'recycle' || action === 'delete') && (
            <div className="access-callout" style={{ marginTop: 0 }} role="alert">
              <div className="access-callout-title">
                <AlertTriangle size={14} strokeWidth={1.75} aria-hidden="true" />
                <span>
                  {cloudSyncCount} {cloudSyncCount === 1 ? 'item is' : 'items are'} in a cloud-synced folder
                </span>
              </div>
              <p className="text-secondary" style={{ fontSize: '12px', marginTop: '4px' }}>
                Removing synced files also deletes them from cloud storage and other synced devices.
              </p>
            </div>
          )}

          {action === 'delete' && (
            <p className="text-danger" style={{ fontSize: '12.5px' }}>
              Permanent deletion cannot be undone.
            </p>
          )}

          {execOutcome && (
            <div className="collector-preview-box">
              <strong>Completed with errors:</strong> {execOutcome.succeeded} succeeded, {execOutcome.failed} failed ·{' '}
              <span className="tabular">{formatBytes(execOutcome.physical_freed_bytes)}</span> freed
              {failedItems.length > 0 && (
                <ul className="collector-err-list">
                  {failedItems.map((it) => (
                    <li key={`${it.group_id}:${it.target_path}`} className="mono">
                      {it.target_path}: {it.error || (it.skipped ? 'Skipped' : 'Failed')}
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {execError && (
            <div className="error-banner" style={{ marginTop: 0 }} role="alert">
              {execError}
            </div>
          )}
        </div>

        <div className="dsm-dialog-foot">
          <button
            ref={confirmCancelBtnRef}
            type="button"
            className="dsm-btn"
            autoFocus
            disabled={executing}
            onClick={() => confirmDialogRef.current?.close('cancel')}
          >
            {execOutcome ? 'Close' : 'Cancel'}
          </button>
          {!execOutcome && (
            <button
              type="button"
              className={`dsm-btn ${action === 'delete' ? 'dsm-btn-danger' : 'dsm-btn-primary'}`}
              disabled={executing || (action === 'delete' && !confirmPermanent)}
              onClick={handleConfirmExecute}
            >
              {executing ? 'Running…' : activeActionLabel}
            </button>
          )}
        </div>
      </dialog>

      {/* Dry-run preview modal */}
      <dialog
        ref={dryRunDialogRef}
        aria-labelledby={dryRunTitleId}
        className="dsm-dialog"
        {...({ closedby: 'any' } as Record<string, string>)}
        onPointerDown={(e) => {
          const dlg = dryRunDialogRef.current;
          if (!dlg) return;
          const r = dlg.getBoundingClientRect();
          dryRunBackdropDownRef.current =
            e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
        }}
        onPointerUp={(e) => {
          const dlg = dryRunDialogRef.current;
          if (!dlg) return;
          const r = dlg.getBoundingClientRect();
          const outside =
            e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
          if (dryRunBackdropDownRef.current && outside && !('closedBy' in HTMLDialogElement.prototype)) {
            dlg.close();
          }
          dryRunBackdropDownRef.current = false;
        }}
      >
        <div className="dsm-dialog-head">
          <h1 id={dryRunTitleId} className="dsm-dialog-title">
            Dry run preview
          </h1>
          <form method="dialog">
            <button ref={dryRunCloseBtnRef} type="submit" className="dsm-btn dsm-btn-sm" autoFocus>
              Close
            </button>
          </form>
        </div>

        {dryRunOutcome && (
          <div className="dsm-dialog-body">
            <div className="diff-stats-strip" style={{ marginBottom: '12px' }}>
              <div className="diff-stat-item">
                <span>Action</span>
                <strong>{activeActionLabel}</strong>
              </div>
              <div className="diff-stat-item">
                <span>Planned</span>
                <strong className="text-positive">{dryRunOutcome.succeeded}</strong>
              </div>
              <div className="diff-stat-item">
                <span>Skipped / failed</span>
                <strong className={notReadyCount > 0 ? 'text-warn' : ''}>
                  {notReadyCount}
                </strong>
              </div>
              <div className="diff-stat-item">
                <span>Apparent saved</span>
                <strong>{formatBytes(dryRunOutcome.apparent_bytes)}</strong>
              </div>
              <div className="diff-stat-item">
                <span>Physical freed</span>
                <strong>{formatBytes(dryRunOutcome.physical_freed_bytes)}</strong>
              </div>
            </div>

            <div className="table-scroll-wrapper" style={{ maxHeight: '52vh' }}>
              <table className="dsm-table">
                <thead>
                  <tr>
                    <th>Target</th>
                    <th>Destination / Keeper</th>
                    <th className="num">Apparent</th>
                    <th className="num">Physical freed</th>
                    <th>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {dryRunOutcome.results.map((item) => (
                    <tr key={`${item.group_id}:${item.target_path}`}>
                      <td className="mono" style={{ maxWidth: '280px', overflow: 'hidden', textOverflow: 'ellipsis' }} title={item.target_path}>
                        {item.target_path}
                      </td>
                      <td className="mono text-secondary" style={{ maxWidth: '260px', overflow: 'hidden', textOverflow: 'ellipsis' }} title={item.dest_path || item.keeper_path}>
                        {item.dest_path || item.keeper_path}
                      </td>
                      <td className="num tabular">{formatBytes(item.apparent_bytes)}</td>
                      <td className="num tabular">{formatBytes(item.physical_freed_bytes)}</td>
                      <td>
                        {item.succeeded ? (
                          <span className="text-positive">Ready</span>
                        ) : (
                          <span className="text-warn" title={item.error || undefined}>
                            {item.error || (item.skipped ? 'Skipped' : 'Ineligible')}
                          </span>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </dialog>
    </>
  );
};
