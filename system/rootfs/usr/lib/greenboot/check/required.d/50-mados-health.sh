#!/bin/sh
# Boot health check for automatic rollback (ADR-004). greenboot runs every
# script in this directory at boot; a failure marks the boot unhealthy, and
# after GREENBOOT_MAX_BOOT_ATTEMPTS unhealthy boots the previous deployment
# is restored. The checks themselves live in `madosctl health-check`.
exec /usr/bin/madosctl health-check
