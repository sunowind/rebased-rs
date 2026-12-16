import { cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { BranchesPopup } from '../BranchesPopup';

vi.mock('../../commit', () => ({
  BranchesPopupContent: () => <input aria-label="Search branches" />,
}));

const anchor = new DOMRect(600, 32, 80, 28);
const originalWidth = window.innerWidth;

afterEach(() => {
  cleanup();
  localStorage.clear();
  window.innerWidth = originalWidth;
});

it('resizes through its corner without stealing search focus and restores the size on reopen', () => {
  window.innerWidth = 1000;
  const onClose = vi.fn();
  const { container, unmount } = render(<BranchesPopup anchor={anchor} onClose={onClose} />);
  const popup = screen.getByRole('dialog', { name: 'Branches' });
  Object.defineProperty(popup, 'offsetWidth', { get: () => parseFloat(popup.style.width) });
  const grip = container.querySelector<HTMLSpanElement>('.branches-popup-resizer')!;
  const search = screen.getByRole('textbox', { name: 'Search branches' });
  search.focus();

  fireEvent.pointerDown(grip, { button: 0, pointerId: 1, clientX: 800 });
  fireEvent.pointerMove(document.body, { pointerId: 1, clientX: 980 });
  expect(popup.style.width).toBe('600px');
  expect(popup.style.left).toBe('392px');
  expect(document.activeElement).toBe(search);
  expect(onClose).not.toHaveBeenCalled();
  fireEvent.pointerUp(document.body, { pointerId: 1 });
  unmount();

  render(<BranchesPopup anchor={anchor} onClose={onClose} />);
  expect(screen.getByRole('dialog').style.width).toBe('600px');
});

it('clamps a resize to the minimum and maximum available widths', () => {
  window.innerWidth = 800;
  const { container } = render(<BranchesPopup anchor={anchor} onClose={vi.fn()} />);
  const popup = screen.getByRole('dialog');
  Object.defineProperty(popup, 'offsetWidth', { get: () => parseFloat(popup.style.width) });
  const grip = container.querySelector<HTMLSpanElement>('.branches-popup-resizer')!;

  fireEvent.pointerDown(grip, { button: 0, pointerId: 1, clientX: 410 });
  fireEvent.pointerMove(document.body, { pointerId: 1, clientX: 110 });
  expect(popup.style.width).toBe('320px');
  fireEvent.pointerMove(document.body, { pointerId: 1, clientX: 890 });
  expect(popup.style.width).toBe('784px');
  expect(popup.style.left).toBe('8px');
});

it('widens toward the left when the right edge is at the viewport and cancels without saving', () => {
  window.innerWidth = 800;
  const { container } = render(<BranchesPopup anchor={anchor} onClose={vi.fn()} />);
  const popup = screen.getByRole('dialog');
  Object.defineProperty(popup, 'offsetWidth', { get: () => parseFloat(popup.style.width) });
  const grip = container.querySelector<HTMLSpanElement>('.branches-popup-resizer-left')!;

  fireEvent.pointerDown(grip, { button: 0, pointerId: 1, clientX: 372 });
  fireEvent.pointerMove(document.body, { pointerId: 1, clientX: 172 });
  expect(popup.style.width).toBe('620px');
  expect(popup.style.left).toBe('172px');
  fireEvent.pointerCancel(grip, { pointerId: 1 });
  fireEvent.pointerUp(document.body, { pointerId: 1 });
  expect(popup.style.width).toBe('420px');
  expect(localStorage.getItem('rebased:app:shell.branchesPopupWidth')).toBeNull();
});
