"""A console or runner binding cannot publish a saved case readback."""
from gt710_synthetic import run_gpu_host_test


if __name__ == '__main__':
    run_gpu_host_test('screen_binding')
