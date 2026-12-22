#!/bin/bash
# Runs the argument as bash with the loom binary on PATH.
export PATH="/home/oxymoron/Projects/loom/bin:$PATH"
exec bash -c "$1"
