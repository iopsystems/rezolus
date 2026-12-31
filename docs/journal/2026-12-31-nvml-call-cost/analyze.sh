#!/bin/bash
# analyze.sh calls-FILE: per part, p50/p90/max per call and of the sweep, the
# share of the sweep's p50 taken by each call's p50, pcie_rx+pcie_tx p50 and
# its share, the pstates seen, the sweep p50 per tenth of the part (time order),
# the time outside the two PCIe calls, the sweep without the five video calls,
# and the p50 of each 60-round block.
f=${1:?file}
names=$(awk '/^CALLS/ {for (i=2;i<=NF;i++) printf "%s ", $i}' "$f")
for part in $(awk '/^PART/ {print $2}' "$f"); do
  echo "== part $part ($(awk -v p=$part '$1=="PART" && $2==p {print $3, $4}' "$f"))"
  awk -v p=$part '$1=="R" && $2==p' "$f" > /tmp/nvml-calls.$$
  n=$(wc -l < /tmp/nvml-calls.$$ | tr -d ' ')
  echo "rounds=$n pstates: $(awk '{print $5}' /tmp/nvml-calls.$$ | sort | uniq -c | awk '{printf "%s:%s ", $2, $1}')"
  pct() { sort -n | awk -v q=$1 '{a[NR]=$1} END {i=int(NR*q/100+0.999999); if(i<1)i=1; print a[i]}'; }
  sw=$(awk '{print $6}' /tmp/nvml-calls.$$ | pct 50)
  printf "%-28s %10s %10s %10s %7s\n" call p50_us p90_us max_us share
  printf "%-28s %10s %10s %10s %7s\n" sweep "$sw" "$(awk '{print $6}' /tmp/nvml-calls.$$ | pct 90)" "$(awk '{print $6}' /tmp/nvml-calls.$$ | pct 100)" ""
  col=7; sum=0
  for nm in $names; do
    p50=$(awk -v c=$col '{print $c}' /tmp/nvml-calls.$$ | pct 50)
    printf "%-28s %10s %10s %10s %6.1f%%\n" $nm $p50 "$(awk -v c=$col '{print $c}' /tmp/nvml-calls.$$ | pct 90)" "$(awk -v c=$col '{print $c}' /tmp/nvml-calls.$$ | pct 100)" "$(echo "$p50 $sw" | awk '{print 100*$1/$2}')"
    sum=$(echo "$sum $p50" | awk '{print $1+$2}')
    col=$((col+1))
  done
  pcie=$(awk '{print $11+$12}' /tmp/nvml-calls.$$ | pct 50)
  echo "sum of call p50s=$sum  sweep p50=$sw  pcie_rx+tx p50=$pcie ($(echo "$pcie $sw" | awk '{printf "%.1f", 100*$1/$2}')% of sweep p50)"
  echo "per-round pcie share p50: $(awk '{print 100*($11+$12)/$6}' /tmp/nvml-calls.$$ | pct 50)%  min: $(awk '{print 100*($11+$12)/$6}' /tmp/nvml-calls.$$ | pct 0)%"
  echo -n "sweep p50 by tenth (time order): "
  awk -v n=$n '{b=int(10*(NR-1)/n); print b, $6}' /tmp/nvml-calls.$$ | sort -k1,1n -k2,2n | awk '{a[$1]=a[$1]" "$2; c[$1]++} END {for (b=0;b<10;b++) {split(substr(a[b],2),v," "); printf "%s ", v[int(c[b]/2+0.5)]}; print ""}'
  echo -n "pcie_rx p50 by tenth: "
  awk -v n=$n '{b=int(10*(NR-1)/n); print b, $11}' /tmp/nvml-calls.$$ | sort -k1,1n -k2,2n | awk '{a[$1]=a[$1]" "$2; c[$1]++} END {for (b=0;b<10;b++) {split(substr(a[b],2),v," "); printf "%s ", v[int(c[b]/2+0.5)]}; print ""}'
  echo "sweep minus sum of calls, per round, p50/max: $(awk '{s=0; for(i=7;i<=25;i++)s+=$i; print $6-s}' /tmp/nvml-calls.$$ | pct 50) $(awk '{s=0; for(i=7;i<=25;i++)s+=$i; print $6-s}' /tmp/nvml-calls.$$ | pct 100)"
  echo "outside pcie (sweep-rx-tx) p50: $(awk '{print $6-$11-$12}' /tmp/nvml-calls.$$ | pct 50)  sweep without the five video calls p50: $(awk '{print $6-($21+$22+$23+$24+$25)}' /tmp/nvml-calls.$$ | pct 50)"
  for b in 0 1 2 3 4; do
    [ "$n" -ge $(( (b+1)*60 )) ] || continue
    echo "  60-round block $b p50: sweep $(sed -n "$((b*60+1)),$((b*60+60))p" /tmp/nvml-calls.$$ | awk '{print $6}' | pct 50)  outside pcie $(sed -n "$((b*60+1)),$((b*60+60))p" /tmp/nvml-calls.$$ | awk '{print $6-$11-$12}' | pct 50)"
  done
  rm -f /tmp/nvml-calls.$$
done
grep -E '^(RC|ERR|GPM|INIT|NOSYM)' "$f"
