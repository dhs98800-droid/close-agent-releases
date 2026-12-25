---
name: office
description: Read, create, edit, render and convert Word, Excel, PowerPoint and PDF files.
when_to_use: the user mentions Word, Excel, PowerPoint, PDF or documents
triggers: office, word, docx, excel, xlsx, spreadsheet, powerpoint, pptx, presentation, pdf, document
tags: office, document, spreadsheet, presentation
---

# Office tasks

Use document_convert, document_render and document_recalculate for Office files.

- Supported inputs: doc, docx, odt, txt, md, html; xls, xlsx, ods, csv; ppt, pptx, odp; pdf (render/read only).
- Word/text outputs: pdf, docx, odt, txt, md, html. Spreadsheet outputs: pdf, xlsx, ods, csv, md, json. Presentation outputs: pdf, pptx, odp, txt, md.
- The input file is never modified. Keep the original unless the user asks to replace it; converted files are saved under the app data directory office-out/ and the absolute path is returned.
- Spreadsheets select a sheet (and optional A1 range) for rendering instead of pages; pages are distinct one-based numbers; dpi is 24..600.
- document_recalculate writes a workbook as xlsx or ods; use it when formulas must be recalculated.
- When a document needs more than the built-in tools offer, use the shell or Python in the workspace and render the result back to check layout.
