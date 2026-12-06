// jsdom shims shared by the web tests (Wave 4): the components under test rely on a few browser
// APIs that jsdom does not implement (ResizeObserver in <Tree> / <Split> / the diff viewer,
// `scrollIntoView` in the popups, `requestAnimationFrame` in the merge controller).

/** Installs the missing DOM APIs (idempotent: existing implementations are kept). */
export function installDomShims(): void {
  const g = globalThis as unknown as Record<string, unknown>;
  if (typeof g.ResizeObserver !== 'function') {
    class ResizeObserverStub {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    g.ResizeObserver = ResizeObserverStub;
  }
  // jsdom has no layout: every clientHeight / clientWidth is 0, which makes the virtualized trees /
  // diff viewers mount only a couple of rows. A fixed size gives the components a realistic viewport.
  for (const prop of ['clientHeight', 'clientWidth'] as const) {
    Object.defineProperty(HTMLElement.prototype, prop, { configurable: true, get: () => 600 });
  }
  if (typeof Element !== 'undefined' && typeof Element.prototype.scrollIntoView !== 'function') {
    Element.prototype.scrollIntoView = function scrollIntoView() {};
  }
  if (typeof g.requestAnimationFrame !== 'function') {
    g.requestAnimationFrame = (cb: FrameRequestCallback) => setTimeout(() => cb(Date.now()), 0) as unknown as number;
    g.cancelAnimationFrame = (id: number) => clearTimeout(id);
  }
  if (typeof window !== 'undefined' && typeof window.matchMedia !== 'function') {
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
  }
}
