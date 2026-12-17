-- sqlite3 -readonly /path/to/native-chats.sqlite < scripts/cache_usage.sql
-- Count shared budgets once. Weight by tokens, never average request percentages.
-- The measured subset includes only budgets with paired input/cache reports.
.headers on
.mode column
WITH budgets AS (
    SELECT used_model_calls AS calls, fresh_input_usage_calls AS paired,
           reported_input_tokens AS input, cached_tokens AS cached,
           reported_fresh_input_tokens AS fresh,
           used_model_calls = input_usage_calls AND used_model_calls = cache_usage_calls
             AND used_model_calls = fresh_input_usage_calls
             AND reported_input_tokens - cached_tokens = reported_fresh_input_tokens AS complete
    FROM ui_request_budgets
    WHERE started_at_ms >= (unixepoch() - 86400) * 1000 AND used_model_calls > 0
), totals AS (
    SELECT count(*) AS budgets_24h, sum(calls) AS calls, sum(paired) AS paired_calls,
           count(*) FILTER (WHERE complete) AS measured_budgets,
           total(input) FILTER (WHERE complete) AS input,
           total(cached) FILTER (WHERE complete) AS cached,
           total(fresh) FILTER (WHERE complete) AS fresh
    FROM budgets
)
SELECT budgets_24h, calls, paired_calls, measured_budgets, input, cached, fresh,
       round(100 * cached / nullif(input, 0), 2) AS measured_reuse_pct,
       CASE WHEN input = 0 OR measured_budgets < budgets_24h THEN 'unverified'
            WHEN cached >= 0.70 * input THEN 'met' ELSE 'below' END AS overall_70_pct
FROM totals;
