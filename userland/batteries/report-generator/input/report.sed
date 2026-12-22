# Turn the CSV header into a title and tidy the rows.
1{
  s/.*/SALES REPORT/
  p
  s/./=/g
}
s/,/ | /g
/seeds/{
  s/$/  (packets)/
}
/^2026-03/,/^2026-04/!d
