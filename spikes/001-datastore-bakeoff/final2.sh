#!/usr/bin/env bash
cd "$(dirname "$0")"
STORES="xtdb surreal" bash run-all.sh
STORES=xtdb TAG=-lowmem XT_MEM=1g XT_JAVA="-Xmx512m -XX:MaxDirectMemorySize=384m" bash run-all.sh
