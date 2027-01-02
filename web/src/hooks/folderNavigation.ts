export interface FolderNavState {
  stack: string[];
  index: number;
}

const MAX_HISTORY = 100;

export function createFolderNavState(initialPath: string | null): FolderNavState {
  if (!initialPath) return { stack: [], index: -1 };
  return { stack: [initialPath], index: 0 };
}

export function currentFolderNavPath(state: FolderNavState): string | null {
  if (state.index < 0 || state.index >= state.stack.length) return null;
  return state.stack[state.index];
}

export function pushFolderNavPath(state: FolderNavState, nextPath: string): FolderNavState {
  if (!nextPath) return state;
  const cur = currentFolderNavPath(state);
  if (cur === nextPath) return state;
  const base = state.index >= 0 ? state.stack.slice(0, state.index + 1) : [];
  base.push(nextPath);
  if (base.length > MAX_HISTORY) {
    base.splice(0, base.length - MAX_HISTORY);
  }
  return { stack: base, index: base.length - 1 };
}

export function stepFolderNavBack(state: FolderNavState): FolderNavState {
  if (state.index <= 0) return state;
  return { stack: state.stack, index: state.index - 1 };
}

export function stepFolderNavForward(state: FolderNavState): FolderNavState {
  if (state.index < 0 || state.index >= state.stack.length - 1) return state;
  return { stack: state.stack, index: state.index + 1 };
}

export function canStepFolderNavBack(state: FolderNavState): boolean {
  return state.index > 0;
}

export function canStepFolderNavForward(state: FolderNavState): boolean {
  return state.index >= 0 && state.index < state.stack.length - 1;
}
