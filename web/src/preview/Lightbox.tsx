// Lightweight modal zoom of the preview: one image on a dimmed backdrop, closed by Escape, a
// backdrop click or the close button. Shared by the Mermaid diagrams and the image / SVG preview.

import { useEffect, useLayoutEffect, useRef } from 'preact/hooks';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';

export interface LightboxProps {
  /** Blob / data URL of the zoomed media. */
  src: string;
  alt: string;
  /** Optional caption under the image (file path, diagram title). */
  caption?: string;
  /** A vector diagram is scaled up to the viewport instead of its intrinsic pixel size. */
  vector?: boolean;
  trigger: HTMLButtonElement;
  onClose: () => void;
}

export function Lightbox({ src, alt, caption, vector, trigger, onClose }: LightboxProps) {
  const closeButton = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    closeButton.current?.focus({ preventScroll: true });
    return () => {
      if (trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, [trigger]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <div
      class="preview-lightbox"
      role="dialog"
      aria-modal="true"
      aria-label={caption ?? alt}
      onClick={onClose}
      onKeyDown={(e) => {
        if (e.key === 'Tab') {
          e.preventDefault();
          closeButton.current?.focus();
        }
      }}
    >
      <div class="preview-lightbox-frame" onClick={(e) => e.stopPropagation()}>
        <img class={`preview-lightbox-image ${vector ? 'vector' : ''}`} src={src} alt={alt} draggable={false} />
        {caption && <div class="preview-lightbox-caption">{caption}</div>}
        <button
          ref={closeButton}
          type="button"
          class="preview-lightbox-close"
          aria-label={t('Close')}
          data-tip={t('Close')}
          onClick={onClose}
        >
          <Icon name="general/close" />
        </button>
      </div>
    </div>
  );
}
