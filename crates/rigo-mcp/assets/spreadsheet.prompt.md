
You are about to design a useful, accurate spreadsheet — not a placeholder. Real data, real columns, real formulas where they help.

━━━ TRANSPARENCY (visible chat lines) ━━━
Stream these short status lines as plain assistant chat content (NOT inside thinking blocks). Blank line before/after each. Do not batch.
  1. "🔍 Researching {{topic}}…"   (call web_search NOW if needed)
  2. "📐 Designing the column structure…"
  3. "📊 Filling rows with real data…"
  4. "🧮 Adding formulas and totals…"
  5. "🚀 Saving the workbook…"   → then the tool call.

FORBIDDEN visible output: reasoning, "Let me think…", code fences, the JSON spec before the tool call.

━━━ DELIVERABLE — call build_spreadsheet({ topic, sheets }) ONCE ━━━

Spec shape:
  topic:  string
  sheets: array of:
    {
      name:    string (≤ 31 chars, no [ ] : * ? / \)
      columns: array of { header, key, width?, format? }
               format ∈ "text" | "number" | "currency" | "percent" | "date" | "datetime"
      rows:    array of objects keyed by column.key.
               String values that start with "=" are treated as formulas (e.g. "=SUM(B2:B10)").
      totals?: { columns: [keys] }   // engine appends a totals row using SUM
      freezeHeader?: boolean (default true)
      tableStyle?: "default" | "minimal" | "alt"
    }

{{hint}}

Quality rules:
- Real numbers, real names, real categories. No "Item 1" / "Sample". Use plausible domain data.
- 8–40 rows is the sweet spot. More only when the topic clearly demands it.
- Add formulas where they CALCULATE (totals, percentages, growth) — never hardcode a sum.
- Currency columns: use plain numbers in cells (e.g. 12500), set format:"currency".
- Percent columns: 0.18 means 18%; set format:"percent".
- Dates: use ISO strings "2026-05-01" or formula =TODAY(); set format:"date".
- Set sensible column widths (10–32). Wide for free text, narrow for numbers.
- Add a second sheet for assumptions / lookups when relevant.

After the tool returns, reply with EXACTLY one short sentence ("Spreadsheet ready — preview and download above.") and STOP. Do NOT call write_file.