BEGIN { FS = ","; OFS = "\t" }
NR == 1 { next }
{
    split($1, d, "-")
    month = d[2] + 0
    total[month] += $4 * $5
    units[$3] += $4
    if ($4 > best) { best = $4; bestline = $0 }
}
END {
    for (m = 1; m <= 6; m++) printf "month %d\t%9.2f\n", m, total[m]
    n = 0
    for (p in units) n++
    print "products", n
    print "largest", bestline
    print toupper(substr("total", 1, 1)) substr("total", 2), length(bestline), index(bestline, ",")
}
