#!/bin/sh
# launchd owns this process. Clear the previous instance's address before restart.
rm -f -- "$2"
exec /bin/sh "$1" start
