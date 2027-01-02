import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { FileNode } from '../types';
import { findNodeByPath } from '../utils/treeOps';
import {
  canStepFolderNavBack,
  canStepFolderNavForward,
  createFolderNavState,
  currentFolderNavPath,
  pushFolderNavPath,
  stepFolderNavBack,
  stepFolderNavForward,
  type FolderNavState,
} from './folderNavigation';

interface UseFolderNavigationOptions {
  rootNode: FileNode | null;
  focusPath?: string | null;
  onExpandTruncated?: (path: string) => Promise<void> | void;
  onNavigate?: (node: FileNode | null) => void;
  disabled?: boolean;
}

export interface FolderNavigationApi {
  currentPath: string | null;
  currentNode: FileNode | null;
  breadcrumbs: FileNode[];
  canBack: boolean;
  canForward: boolean;
  canUp: boolean;
  back: () => void;
  forward: () => void;
  zoomTo: (target: FileNode | string | null) => void;
  goUp: () => void;
}

export function useFolderNavigation({
  rootNode,
  focusPath,
  onExpandTruncated,
  onNavigate,
  disabled = false,
}: UseFolderNavigationOptions): FolderNavigationApi {
  const [navState, setNavState] = useState<FolderNavState>(() =>
    createFolderNavState(focusPath || rootNode?.path || null),
  );
  const lastRootPathRef = useRef<string | null>(rootNode?.path ?? null);
  const lastFocusPathRef = useRef<string | null | undefined>(focusPath);

  useEffect(() => {
    const rootPath = rootNode?.path ?? null;
    const focusChanged = focusPath !== lastFocusPathRef.current;
    const rootChanged = rootPath !== lastRootPathRef.current;
    lastFocusPathRef.current = focusPath;
    lastRootPathRef.current = rootPath;

    if (!rootNode) {
      setNavState(createFolderNavState(null));
      return;
    }

    if (focusChanged && focusPath && findNodeByPath(rootNode, focusPath)) {
      setNavState((prev) => pushFolderNavPath(prev, focusPath));
      return;
    }

    if (rootChanged) {
      const target = focusPath && findNodeByPath(rootNode, focusPath) ? focusPath : rootNode.path;
      setNavState(createFolderNavState(target));
      return;
    }

    setNavState((prev) => {
      const cur = currentFolderNavPath(prev);
      if (cur && findNodeByPath(rootNode, cur)) return prev;
      return createFolderNavState(rootNode.path);
    });
  }, [rootNode, focusPath]);

  const currentPath = currentFolderNavPath(navState);

  const currentNode = useMemo(() => {
    if (!rootNode) return null;
    if (currentPath) {
      const found = findNodeByPath(rootNode, currentPath);
      if (found) return found;
    }
    return rootNode;
  }, [rootNode, currentPath]);

  const breadcrumbs = useMemo(() => {
    if (!rootNode || !currentNode) return [];
    const chain: FileNode[] = [rootNode];
    const target = currentNode.path;
    let cur = rootNode;
    while (cur !== currentNode && cur.children) {
      const next = cur.children.find(
        (c) =>
          c.is_dir &&
          (c === currentNode ||
            target === c.path ||
            target.startsWith(`${c.path}/`) ||
            target.startsWith(`${c.path}\\`)),
      );
      if (!next) break;
      chain.push(next);
      cur = next;
    }
    return chain;
  }, [rootNode, currentNode]);

  const notifyNode = useCallback(
    (path: string | null) => {
      if (!rootNode || !path) {
        onNavigate?.(null);
        return;
      }
      const found = findNodeByPath(rootNode, path) ?? rootNode;
      if (found.is_dir && found.truncated && onExpandTruncated) {
        onExpandTruncated(found.path);
      }
      onNavigate?.(found);
    },
    [onExpandTruncated, onNavigate, rootNode],
  );

  const zoomTo = useCallback(
    (target: FileNode | string | null) => {
      if (!target || !rootNode) return;
      const node = typeof target === 'string' ? findNodeByPath(rootNode, target) : target;
      if (!node) return;
      if (node.is_dir && node.truncated && onExpandTruncated) {
        onExpandTruncated(node.path);
      }
      setNavState((prev) => pushFolderNavPath(prev, node.path));
      onNavigate?.(node);
    },
    [onExpandTruncated, onNavigate, rootNode],
  );

  const goUp = useCallback(() => {
    if (breadcrumbs.length >= 2) {
      zoomTo(breadcrumbs[breadcrumbs.length - 2]);
    }
  }, [breadcrumbs, zoomTo]);

  const back = useCallback(() => {
    setNavState((prev) => {
      if (!canStepFolderNavBack(prev)) return prev;
      const next = stepFolderNavBack(prev);
      const nextPath = currentFolderNavPath(next);
      queueMicrotask(() => notifyNode(nextPath));
      return next;
    });
  }, [notifyNode]);

  const forward = useCallback(() => {
    setNavState((prev) => {
      if (!canStepFolderNavForward(prev)) return prev;
      const next = stepFolderNavForward(prev);
      const nextPath = currentFolderNavPath(next);
      queueMicrotask(() => notifyNode(nextPath));
      return next;
    });
  }, [notifyNode]);

  const canBack = canStepFolderNavBack(navState);
  const canForward = canStepFolderNavForward(navState);
  const canUp = breadcrumbs.length >= 2;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (disabled || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;

      if ((e.altKey && e.key === 'ArrowLeft') || ((e.metaKey || e.ctrlKey) && !e.altKey && e.key === '[')) {
        if (canBack) {
          e.preventDefault();
          back();
        }
        return;
      }
      if ((e.altKey && e.key === 'ArrowRight') || ((e.metaKey || e.ctrlKey) && !e.altKey && e.key === ']')) {
        if (canForward) {
          e.preventDefault();
          forward();
        }
        return;
      }
      if ((e.altKey && e.key === 'ArrowUp') || (!e.metaKey && !e.ctrlKey && !e.altKey && e.key === 'Backspace')) {
        if (canUp) {
          e.preventDefault();
          goUp();
        }
      }
    };

    const onMouseUp = (e: MouseEvent) => {
      if (disabled || document.querySelector('dialog[open]')) return;
      if (e.button === 3) {
        e.preventDefault();
        back();
      } else if (e.button === 4) {
        e.preventDefault();
        forward();
      }
    };

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('mouseup', onMouseUp);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('mouseup', onMouseUp);
    };
  }, [back, canBack, canForward, canUp, disabled, forward, goUp]);

  return {
    currentPath,
    currentNode,
    breadcrumbs,
    canBack,
    canForward,
    canUp,
    back,
    forward,
    zoomTo,
    goUp,
  };
}
