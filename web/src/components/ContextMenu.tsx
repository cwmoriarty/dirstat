import React, { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

export interface ContextMenuItem {
  id: string;
  label: string;
  icon?: React.ReactNode;
  shortcut?: string;
  disabled?: boolean;
  danger?: boolean;
  separatorBefore?: boolean;
  onSelect: () => void;
}

export interface ContextMenuState {
  x: number;
  y: number;
  title?: string;
  items: ContextMenuItem[];
}

interface ContextMenuProps {
  menu: ContextMenuState | null;
  onClose: () => void;
}

export function isMacPlatform(): boolean {
  if (typeof navigator === 'undefined') return false;
  return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);
}

const SUPPORTS_POPOVER =
  typeof HTMLElement !== 'undefined' &&
  Object.prototype.hasOwnProperty.call(HTMLElement.prototype, 'popover');

export const ContextMenu: React.FC<ContextMenuProps> = ({ menu, onClose }) => {
  const menuRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });

  useLayoutEffect(() => {
    if (!menu) return;
    const el = menuRef.current;
    if (el && SUPPORTS_POPOVER) {
      try {
        if (!el.matches(':popover-open')) {
          el.showPopover();
        }
      } catch {
        // Fallback to standard fixed z-index stacking if Top Layer invocation is blocked.
      }
    }
    const pad = 8;
    const width = el?.offsetWidth || 224;
    const height = el?.offsetHeight || 220;
    const left = Math.max(pad, Math.min(window.innerWidth - width - pad, menu.x));
    const top = Math.max(pad, Math.min(window.innerHeight - height - pad, menu.y));
    setPos({ left, top });

    return () => {
      if (el && SUPPORTS_POPOVER) {
        try {
          if (el.matches(':popover-open')) {
            el.hidePopover();
          }
        } catch {
          // Ignore already-closed popover.
        }
      }
    };
  }, [menu]);

  useEffect(() => {
    if (!menu) return;
    const previousFocus = document.activeElement as HTMLElement | null;
    const el = menuRef.current;
    const firstBtn = el?.querySelector<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)');
    firstBtn?.focus();

    const onPointerDown = (e: PointerEvent) => {
      if (el && !el.contains(e.target as Node)) {
        onClose();
      }
    };
    const onScroll = () => onClose();
    const onResize = () => onClose();
    const onBlur = () => onClose();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        return;
      }
      if (e.key === 'Tab') {
        onClose();
        return;
      }
      if (!el) return;
      const buttons = Array.from(
        el.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)'),
      );
      if (buttons.length === 0) return;
      const currentIdx = buttons.indexOf(document.activeElement as HTMLButtonElement);
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        buttons[(currentIdx + 1 + buttons.length) % buttons.length].focus();
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        buttons[(currentIdx - 1 + buttons.length) % buttons.length].focus();
      } else if (e.key === 'Home') {
        e.preventDefault();
        buttons[0].focus();
      } else if (e.key === 'End') {
        e.preventDefault();
        buttons[buttons.length - 1].focus();
      }
    };

    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('wheel', onScroll, { passive: true, capture: true });
    window.addEventListener('resize', onResize);
    window.addEventListener('blur', onBlur);
    window.addEventListener('keydown', onKeyDown, true);

    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('wheel', onScroll, true);
      window.removeEventListener('resize', onResize);
      window.removeEventListener('blur', onBlur);
      window.removeEventListener('keydown', onKeyDown, true);
      if (previousFocus && document.contains(previousFocus)) {
        previousFocus.focus();
      }
    };
  }, [menu, onClose]);

  if (!menu || menu.items.length === 0) return null;

  const popoverProps = SUPPORTS_POPOVER ? ({ popover: 'manual' } as Record<string, string>) : {};

  return createPortal(
    <div
      ref={menuRef}
      {...popoverProps}
      role="menu"
      aria-label={menu.title || 'Actions'}
      className="ctx-menu"
      style={{ left: `${pos.left}px`, top: `${pos.top}px` }}
      onContextMenu={(e) => e.preventDefault()}
    >
      {menu.title && (
        <div className="ctx-menu-title mono" title={menu.title}>
          {menu.title}
        </div>
      )}
      {menu.items.map((item) => (
        <React.Fragment key={item.id}>
          {item.separatorBefore && <div className="ctx-menu-sep" role="separator" />}
          <button
            type="button"
            role="menuitem"
            className={`ctx-menu-item ${item.danger ? 'is-danger' : ''}`}
            disabled={item.disabled}
            onClick={() => {
              onClose();
              item.onSelect();
            }}
          >
            {item.icon && (
              <span className="ctx-menu-icon" aria-hidden="true">
                {item.icon}
              </span>
            )}
            <span className="ctx-menu-label">{item.label}</span>
            {item.shortcut && (
              <span className="ctx-menu-shortcut" aria-hidden="true">
                {item.shortcut}
              </span>
            )}
          </button>
        </React.Fragment>
      ))}
    </div>,
    document.body,
  );
};
