# Public Greenhouse job boards

Use the public board feed for search or triage when the employer’s board token is available from its careers page. Read `https://boards-api.greenhouse.io/v1/boards/{board_token}/jobs` with `web_fetch`. The [Greenhouse Job Board API documentation](https://docs.greenhouse.io/job-board.html#list-jobs) describes the endpoint and fields.

Pass these `records` options. Omit `contains` for an unfiltered sweep.

```json
{
  "array_pointer": "/jobs",
  "fields": {
    "id": "/id",
    "title": "/title",
    "location": "/location/name",
    "url": "/absolute_url",
    "updated_at": "/updated_at"
  },
  "contains": {"pointer": "/title", "text": "machine learning"}
}
```

The optional title filter matches a literal substring. For a broad search, cover alternate titles or omit the filter. Follow `records.next_offset` with the same URL and options to continue. Keep the board and exact post ID with each result. Confirm a posting’s details on the authoritative listing before applying. Use the permitted browser workflow for an application and its receipt-based confirmation.
