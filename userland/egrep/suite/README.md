Capture stdout and status with bcapture --debian. The Debian 3.8 wrapper
omits the upstream warning. After capture, supply the manual stderr
expectation for each case per GNU grep manual, Usage, question 17.

    {prog}: warning: egrep is obsolescent; using grep -E
