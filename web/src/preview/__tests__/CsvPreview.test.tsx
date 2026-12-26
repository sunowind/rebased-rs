// CSV / TSV preview: the RFC 4180 parser (quotes, escaped quotes, embedded newlines, CRLF) and the
// 1,000-row truncation banner of the read-only table.

import { cleanup, render, screen, within } from '@testing-library/preact';
import { afterEach, describe, expect, it } from 'vitest';
import { CsvPreview, MAX_CSV_ROWS, parseCsv } from '../CsvPreview';

afterEach(cleanup);

describe('parseCsv', () => {
  it('splits the header and the data rows', () => {
    const t = parseCsv('name,qty\napple,3\npear,5\n');
    expect(t.header).toEqual(['name', 'qty']);
    expect(t.rows).toEqual([
      ['apple', '3'],
      ['pear', '5'],
    ]);
    expect(t.truncated).toBe(false);
    expect(t.totalRows).toBe(2);
    expect(t.columns).toBe(2);
  });

  it('keeps commas, quotes and newlines of a quoted field', () => {
    const csv = 'a,b\n"one, two",3\n"say ""hi""",4\n"line1\nline2",5\n';
    const t = parseCsv(csv);
    expect(t.rows[0]).toEqual(['one, two', '3']);
    expect(t.rows[1]).toEqual(['say "hi"', '4']);
    expect(t.rows[2]).toEqual(['line1\nline2', '5']);
  });

  it('handles CRLF line endings and a missing trailing newline', () => {
    const t = parseCsv('a,b\r\n1,2\r\n3,4');
    expect(t.rows).toEqual([
      ['1', '2'],
      ['3', '4'],
    ]);
  });

  it('parses tab separated files', () => {
    const t = parseCsv('a\tb\n1\t2\n', '\t');
    expect(t.header).toEqual(['a', 'b']);
    expect(t.rows).toEqual([['1', '2']]);
  });

  it('keeps empty cells and pads short rows with the widest column count', () => {
    const t = parseCsv('a,b,c\n1,,3\n4,5\n');
    expect(t.rows[0]).toEqual(['1', '', '3']);
    expect(t.rows[1]).toEqual(['4', '5']);
    expect(t.columns).toBe(3);
  });

  it('stops after the row cap and reports the full row count', () => {
    const lines = ['n'];
    for (let i = 1; i <= MAX_CSV_ROWS + 5; i++) lines.push(String(i));
    const t = parseCsv(lines.join('\n'));
    expect(t.truncated).toBe(true);
    expect(t.rows).toHaveLength(MAX_CSV_ROWS);
    expect(t.totalRows).toBe(MAX_CSV_ROWS + 5);
  });

  it('keeps only the capped rows while still counting the rest', () => {
    // A small cap keeps the assertion cheap; the parser must not retain the skipped rows.
    const t = parseCsv('a,b\n1,1\n2,2\n3,3\n4,4\n', ',', 2);
    expect(t.header).toEqual(['a', 'b']);
    expect(t.rows).toEqual([
      ['1', '1'],
      ['2', '2'],
    ]);
    expect(t.truncated).toBe(true);
    expect(t.totalRows).toBe(4);
    // Exactly `maxRows` rows are retained, the truncated ones are only counted.
    expect(t.rows.length).toBe(2);
  });

  it('does not mark a file with exactly the cap as truncated', () => {
    const t = parseCsv('a\n1\n2\n', ',', 2);
    expect(t.rows).toHaveLength(2);
    expect(t.truncated).toBe(false);
    expect(t.totalRows).toBe(2);
  });

  it('counts quoted multiline rows, blank rows and trailing data accurately after truncation', () => {
    const csv = ['a,b', '1,x', '2,y', '"line1\nline2",z', '"say ""hi""\nthere",w', '', '""', '"",', 'last,row'].join(
      '\n',
    );
    const t = parseCsv(csv, ',', 2);
    expect(t.header).toEqual(['a', 'b']);
    expect(t.rows).toEqual([
      ['1', 'x'],
      ['2', 'y'],
    ]);
    expect(t.truncated).toBe(true);
    // 2 kept + 2 quoted multiline + 1 empty-quoted-with-delimiter + 1 trailing = 6 (blank and lone "" skipped)
    expect(t.totalRows).toBe(6);
  });

  it('does not mark exact cap followed by blank lines as truncated', () => {
    const t = parseCsv('a\n1\n2\n\n""\n', ',', 2);
    expect(t.rows).toEqual([['1'], ['2']]);
    expect(t.truncated).toBe(false);
    expect(t.totalRows).toBe(2);
  });
});

describe('CsvPreview', () => {
  it('renders a read-only table with a row index column', () => {
    render(<CsvPreview content={'name,qty\napple,3\n'} />);
    const table = screen.getByRole('table');
    expect(within(table).getByRole('columnheader', { name: 'name' })).toBeTruthy();
    expect(within(table).getByRole('columnheader', { name: 'qty' })).toBeTruthy();
    expect(within(table).getByRole('cell', { name: 'apple' })).toBeTruthy();
    expect(within(table).getByRole('cell', { name: '3' })).toBeTruthy();
    // Row index of the first data row.
    expect(within(table).getByRole('cell', { name: '1' })).toBeTruthy();
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('banners the truncated table', () => {
    const lines = ['n'];
    for (let i = 1; i <= MAX_CSV_ROWS + 3; i++) lines.push(String(i));
    render(<CsvPreview content={lines.join('\n')} />);
    const footer = screen.getByRole('status');
    expect(footer.textContent).toBe(`Showing the first ${MAX_CSV_ROWS} of ${MAX_CSV_ROWS + 3} rows.`);
  });

  it('explains an empty table', () => {
    render(<CsvPreview content="" />);
    expect(screen.getByText('The table is empty.')).toBeTruthy();
  });
});
