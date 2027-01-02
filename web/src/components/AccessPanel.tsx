import React, { useState } from 'react';
import { LogOut, ShieldCheck, ShieldOff } from 'lucide-react';
import type { ProductProfile } from '../types';
import { logout, setAccessPassword } from '../api/client';

interface AccessPanelProps {
  product: ProductProfile;
  enabled: boolean;
  onChanged: (enabled: boolean) => void;
  onSignedOut: () => void;
}

type Mode = 'idle' | 'enable' | 'change' | 'disable';

export const AccessPanel: React.FC<AccessPanelProps> = ({ enabled, onChanged, onSignedOut }) => {
  const [mode, setMode] = useState<Mode>('idle');
  const [current, setCurrent] = useState('');
  const [next, setNext] = useState('');
  const [confirm, setConfirm] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ kind: 'ok' | 'error'; text: string } | null>(null);

  const reset = (m: Mode = 'idle') => {
    setMode(m);
    setCurrent('');
    setNext('');
    setConfirm('');
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setMessage(null);
    const removing = mode === 'disable';
    if (!removing) {
      if (next.length < 6) {
        setMessage({ kind: 'error', text: 'Use at least 6 characters' });
        return;
      }
      if (next !== confirm) {
        setMessage({ kind: 'error', text: 'Passwords do not match' });
        return;
      }
    }
    setBusy(true);
    try {
      const nowEnabled = await setAccessPassword(current, removing ? '' : next);
      onChanged(nowEnabled);
      setMessage({
        kind: 'ok',
        text: removing ? 'Password removed' : mode === 'change' ? 'Password changed' : 'Password enabled',
      });
      reset();
    } catch (err: unknown) {
      setMessage({ kind: 'error', text: err instanceof Error ? err.message : 'Update failed' });
    } finally {
      setBusy(false);
    }
  };

  const handleSignOut = async () => {
    await logout();
    onSignedOut();
  };

  return (
    <div className="panel-box">
      <h3>Access</h3>

      <div className="setting-row">
        <div style={{ display: 'flex', gap: '8px', alignItems: 'center' }}>
          <span className={enabled ? 'text-positive' : 'text-warn'}>
            {enabled ? (
              <ShieldCheck size={16} strokeWidth={1.5} aria-hidden="true" />
            ) : (
              <ShieldOff size={16} strokeWidth={1.5} aria-hidden="true" />
            )}
          </span>
          <div className="setting-title">Password {enabled ? 'on' : 'off'}</div>
        </div>
        {mode === 'idle' && (
          <div style={{ display: 'flex', gap: '8px', flexShrink: 0 }}>
            {enabled ? (
              <>
                <button type="button" className="dsm-btn dsm-btn-sm" onClick={() => reset('change')}>
                  Change
                </button>
                <button type="button" className="dsm-btn dsm-btn-sm" onClick={() => reset('disable')}>
                  Turn off
                </button>
                <button type="button" className="dsm-btn dsm-btn-sm" onClick={handleSignOut}>
                  <LogOut size={14} strokeWidth={1.5} aria-hidden="true" />
                  <span>Sign out</span>
                </button>
              </>
            ) : (
              <button type="button" className="dsm-btn dsm-btn-primary dsm-btn-sm" onClick={() => reset('enable')}>
                Set password
              </button>
            )}
          </div>
        )}
      </div>

      {mode !== 'idle' && (
        <form className="access-form" onSubmit={submit}>
          {(mode === 'change' || mode === 'disable') && (
            <input
              type="password"
              className="dsm-input"
              placeholder="Current password"
              aria-label="Current password"
              autoComplete="current-password"
              autoFocus
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
            />
          )}
          {mode !== 'disable' && (
            <>
              <input
                type="password"
                className="dsm-input"
                placeholder="New password"
                aria-label="New password"
                autoComplete="new-password"
                autoFocus={mode === 'enable'}
                value={next}
                onChange={(e) => setNext(e.target.value)}
              />
              <input
                type="password"
                className="dsm-input"
                placeholder="Confirm password"
                aria-label="Confirm password"
                autoComplete="new-password"
                value={confirm}
                onChange={(e) => setConfirm(e.target.value)}
              />
            </>
          )}
          <div style={{ display: 'flex', gap: '8px' }}>
            <button
              type="submit"
              className={`dsm-btn ${mode === 'disable' ? 'dsm-btn-danger' : 'dsm-btn-primary'}`}
              disabled={busy}
            >
              {mode === 'enable' ? 'Enable' : mode === 'change' ? 'Save' : 'Remove'}
            </button>
            <button type="button" className="dsm-btn" onClick={() => reset()} disabled={busy}>
              Cancel
            </button>
          </div>
        </form>
      )}

      {message && (
        <div
          className={message.kind === 'ok' ? 'text-positive' : 'text-danger'}
          style={{ fontSize: '12px', marginTop: '8px' }}
          role="status"
        >
          {message.text}
        </div>
      )}
    </div>
  );
};
