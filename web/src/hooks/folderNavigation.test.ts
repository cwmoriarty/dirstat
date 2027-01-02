import test from 'node:test';
import assert from 'node:assert/strict';
import {
  canStepFolderNavBack,
  canStepFolderNavForward,
  createFolderNavState,
  currentFolderNavPath,
  pushFolderNavPath,
  stepFolderNavBack,
  stepFolderNavForward,
} from './folderNavigation.ts';

test('folder navigation tracks back/forward history and truncates forward stack on new branch', () => {
  let state = createFolderNavState('/root');
  assert.equal(currentFolderNavPath(state), '/root');
  assert.equal(canStepFolderNavBack(state), false);
  assert.equal(canStepFolderNavForward(state), false);

  state = pushFolderNavPath(state, '/root/a');
  state = pushFolderNavPath(state, '/root/a/b');
  assert.equal(currentFolderNavPath(state), '/root/a/b');
  assert.equal(canStepFolderNavBack(state), true);
  assert.equal(canStepFolderNavForward(state), false);

  // Pushing duplicate current path is a no-op
  const dup = pushFolderNavPath(state, '/root/a/b');
  assert.equal(dup, state);

  state = stepFolderNavBack(state);
  assert.equal(currentFolderNavPath(state), '/root/a');
  assert.equal(canStepFolderNavBack(state), true);
  assert.equal(canStepFolderNavForward(state), true);

  state = stepFolderNavForward(state);
  assert.equal(currentFolderNavPath(state), '/root/a/b');
  assert.equal(canStepFolderNavForward(state), false);

  // Stepping back twice then navigating to a new branch clears forward history
  state = stepFolderNavBack(stepFolderNavBack(state));
  assert.equal(currentFolderNavPath(state), '/root');
  assert.equal(canStepFolderNavBack(state), false);

  state = pushFolderNavPath(state, '/root/c');
  assert.equal(currentFolderNavPath(state), '/root/c');
  assert.equal(canStepFolderNavBack(state), true);
  assert.equal(canStepFolderNavForward(state), false);
  assert.deepEqual(state.stack, ['/root', '/root/c']);
});

test('folder navigation caps stack length and handles null initial path', () => {
  let state = createFolderNavState(null);
  assert.equal(currentFolderNavPath(state), null);
  assert.equal(canStepFolderNavBack(state), false);
  assert.equal(canStepFolderNavForward(state), false);

  for (let i = 0; i < 120; i++) {
    state = pushFolderNavPath(state, `/dir/${i}`);
  }
  assert.equal(state.stack.length, 100);
  assert.equal(currentFolderNavPath(state), '/dir/119');
});
