"""Exercise the production BAR drain with a recording register interface."""
from gt710_synthetic import run_gpu_host_test


if __name__ == '__main__':
    run_gpu_host_test('gk208_modeset_io', 'bar_flush')
