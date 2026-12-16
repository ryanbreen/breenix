# GNU awk fixtures

The manifest holds the exact program strings and the inputs directory holds
their stdin. The seed417 cases use eight successive states, starting at 417
and updating before each case with `s = (1664525*s + 1013904223) mod 2^32`.
The low two bits choose addition, subtraction, multiplication or remainder
in that order. The right operand is `1 + ((s >> 8) % 9)` and the filter
divisor is `2 + s % 3`. The bound and nonzero operands keep execution finite
and avoid division by zero. Replay uses the committed data without a generator.

The ORACLE file identifies the GNU executable for each capture. In regex.out
the final separator is empty, so print emits OFS immediately before the final
newline. Keep that space when comparing the streams.
