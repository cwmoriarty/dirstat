import React, { useState, useEffect } from 'react';
import { Check, Copy, Plus, Send, Trash2, X } from 'lucide-react';
import { AppSettings, ProductProfile, TreemapColorBy } from '../types';
import { pruneHistory, sendTestAlert } from '../api/client';
import { AccessPanel } from './AccessPanel';

interface SettingsViewProps {
  product: ProductProfile;
  settings: AppSettings;
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
  authEnabled: boolean;
  onAuthChanged: (enabled: boolean) => void;
  onSignedOut: () => void;
}

function presetsForPlatform(platform: ProductProfile['platform']): string[] {
  if (platform === 'macos') {
    return ['node_modules', '.git', 'DerivedData', '*.sparsebundle', '.Trash'];
  }
  if (platform === 'linux') {
    return ['node_modules', '.git', '.cache', 'Trash', 'target'];
  }
  if (platform === 'windows') {
    return ['node_modules', '.git', 'Temp', '$Recycle.Bin', 'target'];
  }
  return ['node_modules', '.git', '*.sparsebundle', 'Transcode', '@Recycle'];
}

export const SettingsView: React.FC<SettingsViewProps> = ({
  product,
  settings,
  onUpdateSettings,
  authEnabled,
  onAuthChanged,
  onSignedOut,
}) => {
  const isSynology = product.platform === 'synology';
  const excludePresets = presetsForPlatform(product.platform);
  const [pruneResult, setPruneResult] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const [newPattern, setNewPattern] = useState('');
  const excludes = settings.exclude_patterns || [];
  const staleAccessDays = settings.stale_access_days ?? 365;

  const [webhookUrl, setWebhookUrl] = useState(settings.alerts?.webhook_url || '');
  const [volThreshold, setVolThreshold] = useState(settings.alerts?.volume_percent_threshold || 0);
  const [growthThreshold, setGrowthThreshold] = useState(settings.alerts?.growth_gb_threshold || 0);
  const [alertStatus, setAlertStatus] = useState<{ kind: 'ok' | 'error'; text: string } | null>(null);
  const [testingAlert, setTestingAlert] = useState(false);

  useEffect(() => {
    setWebhookUrl(settings.alerts?.webhook_url || '');
    setVolThreshold(settings.alerts?.volume_percent_threshold || 0);
    setGrowthThreshold(settings.alerts?.growth_gb_threshold || 0);
  }, [settings.alerts?.webhook_url, settings.alerts?.volume_percent_threshold, settings.alerts?.growth_gb_threshold]);

  const handlePrune = async () => {
    try {
      const deleted = await pruneHistory(settings.retention_days, settings.max_snapshots);
      setPruneResult(`Removed ${deleted} ${deleted === 1 ? 'snapshot' : 'snapshots'}`);
    } catch (err: unknown) {
      setPruneResult(err instanceof Error ? err.message : 'Prune failed');
    }
  };

  const handleCopyRepo = () => {
    navigator.clipboard?.writeText('https://cpan.zip').then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    });
  };

  const addExclude = (raw: string) => {
    const clean = raw.trim();
    if (!clean || excludes.includes(clean)) return;
    onUpdateSettings({ exclude_patterns: [...excludes, clean] });
    setNewPattern('');
  };

  const removeExclude = (pattern: string) => {
    onUpdateSettings({ exclude_patterns: excludes.filter((p) => p !== pattern) });
  };

  const handleSaveAlerts = (e: React.FormEvent) => {
    e.preventDefault();
    setAlertStatus(null);
    onUpdateSettings({
      alerts: {
        webhook_url: webhookUrl.trim(),
        volume_percent_threshold: volThreshold,
        growth_gb_threshold: growthThreshold,
      },
    });
    setAlertStatus({ kind: 'ok', text: 'Saved' });
  };

  const handleTestAlert = async () => {
    setAlertStatus(null);
    setTestingAlert(true);
    try {
      await sendTestAlert(webhookUrl.trim());
      setAlertStatus({ kind: 'ok', text: 'Test sent' });
    } catch (err: unknown) {
      setAlertStatus({ kind: 'error', text: err instanceof Error ? err.message : 'Webhook test failed' });
    } finally {
      setTestingAlert(false);
    }
  };

  return (
    <div className="settings-container">
      <div className="settings-stack">
        <div className="settings-grid">
          <div className="settings-col">
            <div className="panel-box">
              <h3>Treemap</h3>

              <div className="setting-row">
                <div className="setting-title">Shading</div>
                <select
                  className="dsm-select"
                  aria-label="Treemap shading"
                  value={settings.treemap_shading}
                  onChange={(e) => onUpdateSettings({ treemap_shading: e.target.value as 'cushion' | 'flat' })}
                >
                  <option value="cushion">Cushion</option>
                  <option value="flat">Flat</option>
                </select>
              </div>

              <div className="setting-row">
                <div className="setting-title">Color</div>
                <select
                  className="dsm-select"
                  aria-label="Color scheme"
                  value={settings.treemap_color_by}
                  onChange={(e) =>
                    onUpdateSettings({ treemap_color_by: e.target.value as TreemapColorBy })
                  }
                >
                  <option value="extension">Extension</option>
                  <option value="class">File class</option>
                  <option value="folder">Branch</option>
                  <option value="depth">Depth</option>
                </select>
              </div>

              <div className="setting-row">
                <div className="setting-title">Min tile</div>
                <select
                  className="dsm-select"
                  aria-label="Minimum tile area"
                  value={settings.min_rect_size}
                  onChange={(e) => onUpdateSettings({ min_rect_size: Number(e.target.value) })}
                >
                  <option value={1}>1 px²</option>
                  <option value={4}>4 px²</option>
                  <option value={16}>16 px²</option>
                </select>
              </div>
            </div>

            <div className="panel-box">
              <h3>Exclusions</h3>

              <form
                className="exclude-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  addExclude(newPattern);
                }}
              >
                <input
                  type="text"
                  className="dsm-input mono"
                  style={{ flex: 1 }}
                  placeholder="Name, glob, or path"
                  aria-label="Add exclusion"
                  value={newPattern}
                  onChange={(e) => setNewPattern(e.target.value)}
                />
                <button type="submit" className="dsm-btn" disabled={!newPattern.trim()}>
                  <Plus size={14} strokeWidth={1.5} aria-hidden="true" />
                  <span>Add</span>
                </button>
              </form>

              <div className="chip-row" aria-label="Preset exclusions">
                {excludePresets
                  .filter((p) => !excludes.includes(p))
                  .map((preset) => (
                    <button
                      key={preset}
                      type="button"
                      className="chip chip-preset mono"
                      onClick={() => addExclude(preset)}
                    >
                      + {preset}
                    </button>
                  ))}
              </div>

              {excludes.length > 0 && (
                <div className="chip-row" style={{ marginTop: '12px' }} aria-label="Active exclusions">
                  {excludes.map((pat) => (
                    <span key={pat} className="chip chip-active mono">
                      <span>{pat}</span>
                      <button
                        type="button"
                        className="chip-remove"
                        onClick={() => removeExclude(pat)}
                        aria-label={`Remove ${pat}`}
                      >
                        <X size={12} strokeWidth={1.5} aria-hidden="true" />
                      </button>
                    </span>
                  ))}
                </div>
              )}
            </div>
          </div>

          <div className="settings-col">
            <div className="panel-box">
              <h3>Scanner</h3>

              <div className="setting-row">
                <div className="setting-title">Skip snapshots</div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={settings.skip_snapshots}
                  aria-label="Skip snapshots"
                  className="toggle-switch"
                  onClick={() => onUpdateSettings({ skip_snapshots: !settings.skip_snapshots })}
                >
                  <span className="toggle-thumb" />
                </button>
              </div>

              <div className="setting-row">
                <div className="setting-title">Single filesystem</div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={settings.one_filesystem}
                  aria-label="Stay on single filesystem"
                  className="toggle-switch"
                  onClick={() => onUpdateSettings({ one_filesystem: !settings.one_filesystem })}
                >
                  <span className="toggle-thumb" />
                </button>
              </div>

              {isSynology && (
                <div className="setting-row">
                  <div className="setting-title">DSM internals</div>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={settings.scan_dsm_internals ?? true}
                    aria-label="Include DSM system folders"
                    className="toggle-switch"
                    onClick={() =>
                      onUpdateSettings({ scan_dsm_internals: !(settings.scan_dsm_internals ?? true) })
                    }
                  >
                    <span className="toggle-thumb" />
                  </button>
                </div>
              )}

              <div className="setting-row">
                <label htmlFor="stale-access-days-select" className="setting-title">
                  Stale age
                </label>
                <select
                  id="stale-access-days-select"
                  className="dsm-select"
                  aria-label="Stale file age"
                  value={staleAccessDays}
                  onChange={(e) => onUpdateSettings({ stale_access_days: Number(e.target.value) })}
                >
                  {![90, 180, 365, 730].includes(staleAccessDays) && (
                    <option value={staleAccessDays}>{staleAccessDays} days</option>
                  )}
                  <option value={90}>90 days</option>
                  <option value={180}>180 days</option>
                  <option value={365}>365 days</option>
                  <option value={730}>730 days</option>
                </select>
              </div>

              <div className="setting-row">
                <div className="setting-title">Max snapshots</div>
                <select
                  className="dsm-select"
                  aria-label="Maximum snapshots kept"
                  value={settings.max_snapshots}
                  onChange={(e) => onUpdateSettings({ max_snapshots: Number(e.target.value) })}
                >
                  <option value={10}>10</option>
                  <option value={25}>25</option>
                  <option value={50}>50</option>
                  <option value={100}>100</option>
                </select>
              </div>

              <div className="setting-row">
                <div className="setting-title">Retention</div>
                <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
                  <select
                    className="dsm-select"
                    aria-label="Retention window"
                    value={settings.retention_days}
                    onChange={(e) => onUpdateSettings({ retention_days: Number(e.target.value) })}
                  >
                    <option value={7}>7 days</option>
                    <option value={30}>30 days</option>
                    <option value={90}>90 days</option>
                    <option value={365}>365 days</option>
                  </select>
                  <button type="button" className="dsm-btn" onClick={handlePrune}>
                    <Trash2 size={14} strokeWidth={1.5} aria-hidden="true" />
                    <span>Prune</span>
                  </button>
                </div>
              </div>

              {pruneResult && (
                <div className="text-secondary" style={{ fontSize: '12px', marginTop: '8px' }}>
                  {pruneResult}
                </div>
              )}
            </div>

            {isSynology && (
              <div className="panel-box">
                <h3>Package source</h3>
                <div className="repo-url-display">
                  <code>https://cpan.zip</code>
                  <button type="button" className="dsm-btn dsm-btn-sm" onClick={handleCopyRepo}>
                    {copied ? (
                      <Check size={14} strokeWidth={1.5} aria-hidden="true" />
                    ) : (
                      <Copy size={14} strokeWidth={1.5} aria-hidden="true" />
                    )}
                    <span>{copied ? 'Copied' : 'Copy'}</span>
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>

        {product.daemon_features && (
          <div className="settings-grid">
            <div className="panel-box">
              <h3>Alerts</h3>

              <form onSubmit={handleSaveAlerts}>
                <div className="setting-row" style={{ flexDirection: 'column', alignItems: 'stretch', gap: '8px' }}>
                  <label htmlFor="webhook-url-input" className="setting-title">Webhook URL</label>
                  <input
                    id="webhook-url-input"
                    type="url"
                    className="dsm-input mono"
                    placeholder="https://hooks.slack.com/services/..."
                    value={webhookUrl}
                    onChange={(e) => setWebhookUrl(e.target.value)}
                  />
                </div>

                <div className="setting-row">
                  <div className="setting-title">Volume alert</div>
                  <select
                    className="dsm-select"
                    aria-label="Volume capacity alert threshold"
                    value={volThreshold}
                    onChange={(e) => setVolThreshold(Number(e.target.value))}
                  >
                    <option value={0}>Off</option>
                    <option value={75}>75%</option>
                    <option value={80}>80%</option>
                    <option value={85}>85%</option>
                    <option value={90}>90%</option>
                    <option value={95}>95%</option>
                  </select>
                </div>

                <div className="setting-row">
                  <div className="setting-title">Growth alert</div>
                  <select
                    className="dsm-select"
                    aria-label="Growth alert threshold"
                    value={growthThreshold}
                    onChange={(e) => setGrowthThreshold(Number(e.target.value))}
                  >
                    <option value={0}>Off</option>
                    <option value={10}>10 GB</option>
                    <option value={25}>25 GB</option>
                    <option value={50}>50 GB</option>
                    <option value={100}>100 GB</option>
                    <option value={250}>250 GB</option>
                  </select>
                </div>

                <div className="summary-actions" style={{ marginTop: '12px' }}>
                  <button type="submit" className="dsm-btn dsm-btn-primary">
                    Save
                  </button>
                  <button
                    type="button"
                    className="dsm-btn"
                    disabled={!webhookUrl.trim() || testingAlert}
                    onClick={handleTestAlert}
                  >
                    <Send size={14} strokeWidth={1.5} aria-hidden="true" />
                    <span>{testingAlert ? 'Sending' : 'Test'}</span>
                  </button>
                </div>

                {alertStatus && (
                  <div
                    className={alertStatus.kind === 'ok' ? 'text-positive' : 'text-danger'}
                    style={{ fontSize: '12px', marginTop: '8px' }}
                    role="status"
                  >
                    {alertStatus.text}
                  </div>
                )}
              </form>
            </div>

            <AccessPanel
              product={product}
              enabled={authEnabled}
              onChanged={onAuthChanged}
              onSignedOut={onSignedOut}
            />
          </div>
        )}
      </div>
    </div>
  );
};
