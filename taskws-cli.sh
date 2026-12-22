#!/bin/bash
# Runs the argument as bash with the taskws binary on PATH.
export PATH="/home/oxymoron/Projects/taskws/bin:$PATH"
exec bash -c "$1"
