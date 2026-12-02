/* "Ez" and "FY" share one GNU hash: 33 * ('E' - 'F') + ('z' - 'Y') == 0.
 * This object defines only Ez, so its Bloom filter and chain accept FY's
 * hash without defining FY. */
long Ez = 41;
