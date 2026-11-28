"""Verify the frame census in the production resource uploader's request."""
from gt710_synthetic import run_gpu_host_test


if __name__ == '__main__':
    run_gpu_host_test('gt710_artifact_upload')
