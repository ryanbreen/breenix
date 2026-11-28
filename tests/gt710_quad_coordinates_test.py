"""Count native corner conversions at the ABI and check the resulting vertex bytes."""
from gt710_synthetic import run_gpu_host_test


if __name__ == '__main__':
    run_gpu_host_test('gk208_quad')
