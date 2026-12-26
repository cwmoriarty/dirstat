import React, { useState } from 'react';
import { Lock } from 'lucide-react';
import { login } from '../api/client';

interface LoginScreenProps {
  productName?: string;
  onSuccess: () => void;
}

export const LoginScreen: React.FC<LoginScreenProps> = ({ productName, onSuccess }) => {
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!password) return;
    setBusy(true);
    setError(null);
    try {
      await login(password);
      onSuccess();
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : 'Sign in failed');
      setPassword('');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-shell">
      <form className="login-card" onSubmit={handleSubmit}>
        <div className="login-mark" aria-hidden="true">
          <Lock size={18} strokeWidth={1.5} />
        </div>
        <h1 className="login-title">{productName || 'DirStat'} is locked</h1>
        <p className="login-desc">Enter the access password for this instance.</p>
        <input
          type="password"
          className="dsm-input login-input"
          placeholder="Password"
          autoComplete="current-password"
          autoFocus
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          aria-label="Access password"
        />
        {error && (
          <div className="login-error" role="alert">
            {error}
          </div>
        )}
        <button type="submit" className="dsm-btn dsm-btn-primary login-submit" disabled={busy || !password}>
          {busy ? 'Signing in' : 'Sign in'}
        </button>
      </form>
    </div>
  );
};
