SELECT e.book, e.exposure, p.selections
FROM prod_main.risk.exposure e
JOIN (
    SELECT book, count(*) AS selections
    FROM prod_main.trading.positions
    GROUP BY book
) p USING (book)
ORDER BY e.exposure DESC
LIMIT getvariable('top')::INT;
