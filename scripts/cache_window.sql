-- sqlite3 -readonly /path/to/native-chats.sqlite < scripts/cache_window.sql
-- Only budgets started inside the window. Include one row per budget per provider.
.headers on
.mode column
.nullvalue unknown
SELECT datetime(start_ms/1000,'unixepoch','localtime') AS local_start,
       datetime(end_ms/1000,'unixepoch','localtime') AS local_end,
       CASE WHEN unixepoch()*1000 >= end_ms THEN 'closed' ELSE 'collecting' END AS window
FROM ui_cache_window;

WITH metrics AS (
  SELECT provider,sum(calls) calls,sum(paired) paired,total(input) input,total(cached) cached
  FROM ui_cache_usage JOIN ui_cache_window USING(start_ms) GROUP BY provider
), names AS (
  SELECT provider FROM ui_cache_roster JOIN ui_cache_window USING(start_ms)
  UNION SELECT provider FROM metrics
), totals AS (
  SELECT names.provider,coalesce(calls,0) calls,coalesce(paired,0) paired,input,cached FROM names LEFT JOIN metrics USING(provider)
  UNION ALL SELECT 'ALL',coalesce(sum(calls),0),coalesce(sum(paired),0),sum(input),sum(cached) FROM metrics
)
SELECT provider,calls,paired,CASE WHEN paired>0 THEN cast(input AS INTEGER) END AS paired_input,
       CASE WHEN paired>0 THEN cast(cached AS INTEGER) END AS cached,
       CASE WHEN paired>0 THEN cast(input-cached AS INTEGER) END AS fresh, round(100.0*cached/nullif(input,0),2) AS reuse_pct,
       CASE WHEN provider='ALL' AND calls<>(SELECT coalesce(sum(used_model_calls),0)
            FROM ui_request_budgets b,ui_cache_window w WHERE b.started_at_ms>=w.start_ms AND b.started_at_ms<w.end_ms)
            THEN 'unreconciled'
            WHEN calls=0 THEN 'no traffic' WHEN paired=0 OR input=0 THEN 'unknown'
            WHEN paired<>calls THEN 'partial' WHEN cached >= 0.7*input THEN 'met' ELSE 'below' END AS target
FROM totals ORDER BY provider='ALL',provider;

-- Compare outcome signals against the preceding 24 hours. Shared budgets count once.
-- Parent and worker outcomes cannot establish semantic answer quality.
WITH tasks AS (
 SELECT CASE WHEN b.started_at_ms<w.start_ms THEN 'previous' ELSE 'current' END period,
        t.status,b.used_model_calls calls,b.active_ms,b.fresh_input_usage_calls reports,b.reported_fresh_input_tokens fresh
 FROM ui_cache_window w JOIN ui_request_budgets b ON b.started_at_ms>=w.start_ms-86400000 AND b.started_at_ms<w.end_ms
 LEFT JOIN ui_runtime_runs r ON r.id=b.id
 LEFT JOIN native_chat_turns t ON t.chat_id=json_extract(r.spec,'$.session') AND t.request_id=json_extract(r.spec,'$.request')
 WHERE b.used_model_calls>0
), ranked AS (
 SELECT *,row_number() OVER(PARTITION BY period,status ORDER BY active_ms) rank_in_status,
        count(*) OVER(PARTITION BY period,status) n FROM tasks
)
SELECT period,count(*) tasks,sum(calls) calls,sum(reports) paired,
       count(*) FILTER(WHERE status='completed') completed,
       count(*) FILTER(WHERE status='failed') failed,
       count(*) FILTER(WHERE status='unverified') unverified,
       count(*) FILTER(WHERE status='interrupted') interrupted,
       count(*) FILTER(WHERE status='cancelled') cancelled,
       count(*) FILTER(WHERE status='running') running,
       count(*) FILTER(WHERE status IS NULL) unlinked,
       round(avg(active_ms) FILTER(WHERE status='completed' AND rank_in_status IN ((n+1)/2,(n+2)/2))/1000,2) median_s,
       round(avg(fresh) FILTER(WHERE status='completed' AND reports=calls)) fresh_per_complete
FROM ranked GROUP BY period ORDER BY period DESC;
