CREATE OR REPLACE TABLE prod_main.trading.positions AS
SELECT book, selection_id, sum(stake) AS stake, sum(stake * (price - 1)) AS liability
FROM prod_main.raw.bets
WHERE settled_at IS NULL
GROUP BY book, selection_id;
