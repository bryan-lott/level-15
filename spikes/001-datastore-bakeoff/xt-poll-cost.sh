#!/usr/bin/env bash
# Sample XTDB container CPU while N subscribers poll for changes.
cd "$(dirname "$0")"
cpu() { docker stats --no-stream --format '{{.CPUPerc}}' bo-xtdb; }
out=results/xtdeep-poll.txt
sleep 5
echo "idle: $(cpu) $(cpu) $(cpu)" | tee $out
for cfg in "1 50" "10 50" "10 250" "30 50"; do
  set -- $cfg
  ./target/release/examples/xtdeep poll 25 "$1" "$2" > /tmp/poll.out 2>&1 &
  sleep 8
  s="$(cpu) $(cpu) $(cpu) $(cpu)"
  wait
  echo "subscribers=$1 interval=${2}ms: cpu samples $s | $(cat /tmp/poll.out)" | tee -a $out
  sleep 3
done
docker stats --no-stream --format 'mem after: {{.MemUsage}}' bo-xtdb | tee -a $out
