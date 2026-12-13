// Date like IntelliJ's DateFormatUtil.formatPrettyDateTime: "Today 6:56 pm", "Yesterday …", or "17/6/26, 6:56 pm".
// The formatters are created once: passing options to toLocaleTimeString/String per row allocated a new Intl
// object for every visible date in the Stash / Shelf lists.
import { t } from '../lib/l10n';

const timeFormat = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const dateFormat = new Intl.DateTimeFormat(undefined, { year: '2-digit', month: 'numeric', day: 'numeric' });

export function formatDate(unixSeconds: number): string {
  const d = new Date(unixSeconds * 1000);
  const now = new Date();
  // IntelliJ lower-cases the meridiem ("6:56 pm"); zh-cn and 24h locales are unaffected.
  const time = timeFormat.format(d).toLowerCase();
  const sameDay = (a: Date, b: Date) =>
    a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
  if (sameDay(d, now)) return t('Today {0}', time);
  const y = new Date(now);
  y.setDate(now.getDate() - 1);
  if (sameDay(d, y)) return t('Yesterday {0}', time);
  return `${dateFormat.format(d)}, ${time}`;
}
