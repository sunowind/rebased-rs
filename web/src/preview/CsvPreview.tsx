// CSV / TSV preview: a clean RFC 4180 parser and a compact read-only table with a sticky header.
//
// The parser handles quoted fields, escaped `""`, embedded newlines and CRLF, and stops after
// `MAX_CSV_ROWS` data rows so a multi-megabyte export cannot freeze the webview. The truncated
// table says how many rows exist in total.

import { useMemo } from 'preact/hooks';
import { t } from '../lib/l10n';

/** Data rows rendered from one file (the header row is always shown in addition). */
export const MAX_CSV_ROWS = 1000;

export interface ParsedCsv {
  /** First row of the file, used as the column header. */
  header: string[];
  /** At most `maxRows` data rows. */
  rows: string[][];
  /** True when the file has more data rows than the preview shows. */
  truncated: boolean;
  /** Number of data rows found in the whole file (parsing stops early once truncated). */
  totalRows: number;
  /** Largest column count of the parsed rows, header included. */
  columns: number;
}

const isBlankRow = (row: readonly string[]) => row.length === 0 || (row.length === 1 && row[0] === '');

/**
 * Parses delimiter separated text (RFC 4180): quoted fields with `""` escapes, embedded line
 * breaks inside quotes, CRLF or LF row breaks, and an optional trailing newline.
 *
 * Only the header and the first `maxRows` data rows are kept; past that the parser keeps scanning
 * (to report the real row count / `truncated`) but no longer retains the rows.
 */
export function parseCsv(content: string, delimiter = ',', maxRows = MAX_CSV_ROWS): ParsedCsv {
  const rows: string[][] = [];
  let header: string[] | undefined;
  let totalRows = 0;
  let truncated = false;
  let row: string[] = [];
  let field = '';
  let quoted = false;
  let i = 0;
  const pushRow = () => {
    row.push(field);
    field = '';
    if (!isBlankRow(row)) {
      if (header === undefined) header = row;
      else {
        totalRows++;
        if (rows.length < maxRows) rows.push(row);
        else truncated = true;
      }
    }
    row = [];
  };
  while (i < content.length) {
    const ch = content[i];
    if (quoted) {
      if (ch === '"') {
        if (content[i + 1] === '"') {
          field += '"';
          i += 2;
          continue;
        }
        quoted = false;
        i++;
        continue;
      }
      field += ch;
      i++;
      continue;
    }
    if (ch === '"' && field === '') {
      quoted = true;
      i++;
      continue;
    }
    if (ch === delimiter) {
      row.push(field);
      field = '';
      i++;
      continue;
    }
    if (ch === '\r' || ch === '\n') {
      i += ch === '\r' && content[i + 1] === '\n' ? 2 : 1;
      pushRow();
      if (rows.length >= maxRows) break;
      continue;
    }
    field += ch;
    i++;
  }
  if (rows.length >= maxRows && i < content.length) {
    // Once the kept buffer is full, count remaining non-blank rows without allocating fields or row arrays.
    let hasPrevFields = false;
    let fieldEmpty = true;
    while (i < content.length) {
      const ch = content[i];
      if (quoted) {
        if (ch === '"') {
          if (content[i + 1] === '"') {
            fieldEmpty = false;
            i += 2;
            continue;
          }
          quoted = false;
          i++;
          continue;
        }
        fieldEmpty = false;
        i++;
        continue;
      }
      if (ch === '"' && fieldEmpty) {
        quoted = true;
        i++;
        continue;
      }
      if (ch === delimiter) {
        hasPrevFields = true;
        fieldEmpty = true;
        i++;
        continue;
      }
      if (ch === '\r' || ch === '\n') {
        i += ch === '\r' && content[i + 1] === '\n' ? 2 : 1;
        if (hasPrevFields || !fieldEmpty) {
          totalRows++;
          truncated = true;
        }
        hasPrevFields = false;
        fieldEmpty = true;
        continue;
      }
      fieldEmpty = false;
      i++;
    }
    if (hasPrevFields || !fieldEmpty) {
      totalRows++;
      truncated = true;
    }
  } else if (field !== '' || row.length) {
    pushRow();
  }

  let columns = header?.length ?? 0;
  for (const r of rows) columns = Math.max(columns, r.length);
  return { header: header ?? [], rows, truncated, totalRows, columns };
}

export interface CsvPreviewProps {
  /** Raw text of the file. */
  content: string;
  /** Field separator; `.tsv` files use a tab. */
  delimiter?: ',' | '\t';
}

export function CsvPreview({ content, delimiter = ',' }: CsvPreviewProps) {
  const table = useMemo(() => parseCsv(content, delimiter), [content, delimiter]);
  const { header, rows, columns } = table;

  if (!rows.length && !header.length) {
    return (
      <div class="preview-notice">
        <div class="preview-notice-title">{t('The table is empty.')}</div>
      </div>
    );
  }

  const cols = Array.from({ length: columns }, (_, i) => i);
  return (
    <div class="preview-csv">
      <div class="preview-csv-scroll">
        <table class="preview-csv-table ui-mono">
          <thead>
            <tr>
              <th class="preview-csv-index" scope="col">
                #
              </th>
              {cols.map((i) => (
                <th key={i} scope="col">
                  {header[i] ?? ''}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, r) => (
              <tr key={r}>
                <td class="preview-csv-index">{r + 1}</td>
                {cols.map((c) => (
                  <td key={c}>{row[c] ?? ''}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {table.truncated && (
        <div class="preview-csv-footer" role="status">
          {t('Showing the first {0} of {1} rows.', rows.length, table.totalRows)}
        </div>
      )}
    </div>
  );
}
