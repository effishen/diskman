#!/bin/bash
# Full matrix. Results in /tmp/matrix.txt
D=$(cd "$(dirname "$0")/.." && pwd)
{
for v in pi ext4 pinocsum orphan noflex noresize smallinode ext3 ext2 k1 full; do $D/tests/run.sh $v; done
LABEL=gpt TAG=gpt $D/tests/run.sh pi
LABEL=logical TAG=logical $D/tests/run.sh pi
CARD=4000 TAG=pi4g $D/tests/run.sh pi
CARD=3000 TAG=k1_3g $D/tests/run.sh k1
DISKMAN_TEST_DEINDEX=1 KEEPIMG=1 TAG=deindex IMG=/tmp/t_pi.img $D/tests/run.sh pi
DISKMAN_TEST_DEINDEX=1 KEEPIMG=1 TAG=deindex_k1 IMG=/tmp/t_k1.img $D/tests/run.sh k1
$D/tests/extra.sh
} > /tmp/matrix.txt 2>&1
echo MATRIX DONE >> /tmp/matrix.txt
