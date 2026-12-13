#!/bin/sh
# DEVELOPMENT IMAGES ONLY: the rollback test (tests/smoke/rollback_test.py)
# boots a deployment with this kernel argument to play a broken update.
# Every other boot passes.
if grep -qw 'mados.test_broken_update=1' /proc/cmdline; then
    echo "simulated broken update (mados.test_broken_update=1)"
    exit 1
fi
exit 0
