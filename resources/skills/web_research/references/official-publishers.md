# SEC and Canadian securities publications

## SEC EDGAR

- If an EDGAR archive page is unreadable, use the exact issuer CIK from the archive URL. API paths use ten digits, padded with zeros on the left. Use the `alternative_sources` links returned by `web_fetch` or the templates in `publisher-routes.json`.
- Check SEC Submissions for the filing identity, document name, accession number and filing date. Use Company Facts or Company Concept for tagged figures. Match the unit, reporting period and accession number to the filing under review. Where a figure is restated, use the filing relevant to the task.
- Use the filing or the issuer's corresponding financial statements for passages and untagged facts. Use the source that supports each claim when citing it.

## Joint Staff Notice 31-369

- If the CIRO listing opens an access page, use the CSA's co-published PDF, listed in `publisher-routes.json`. Check that the PDF identifies Joint Staff Notice 31-369 and the finfluencer topic before attributing passages to it.
