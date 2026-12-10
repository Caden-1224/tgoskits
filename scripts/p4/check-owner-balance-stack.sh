#!/usr/bin/env bash
# Check owner-balance entry frames in the default cumulative P4 ELF.
# This is not a bound on the full scheduler call chain.
set -euo pipefail
if [[ $# != 1 ]]; then
    echo "Usage: $0 P4_CUMULATIVE_SMP_ELF" >&2
    exit 2
fi
elf=$1
symbols=$(riscv64-linux-gnu-nm -C --defined-only "$elf")
entry_frame_bytes() {
    local addr
    addr=$(awk -v name="$1" \
        '$2 ~ /^[tT]$/ && $3 ~ /::model::TaskSystem>::/ && $3 ~ ("::" name "([.$]|$)") {print $1}' \
        <<< "$symbols")
    [[ $addr =~ ^[[:xdigit:]]+$ ]] || { echo "Could not identify unique function: $1" >&2; return 1; }
    riscv64-linux-gnu-objdump -d --start-address="0x$addr" --stop-address="$((16#$addr + 4))" "$elf" |
        awk -v name="$1" '/addi[[:space:]]+sp,sp,-[0-9]+$/ { sub(/^.*sp,sp,-/, ""); print; found++ }
            END { if (found != 1) { print "Could not read entry frame: " name > "/dev/stderr"; exit 1 } }'
}
owner=$(entry_frame_bytes service_owner_balance)
fair=$(entry_frame_bytes balance_fair)
# The scans are sequential, so only the larger child frame overlaps the owner.
# Leave at least 3 KiB of the 5 KiB static stack for the rest of the call chain.
budget=2048
if (( owner + fair > budget )); then
    printf 'Owner and Fair alone use %d B, exceeding the %d B budget\n' "$((owner + fair))" "$budget" >&2
    exit 1
fi
push=$(entry_frame_bytes push_rt_deadline_from_root_domain)
peak=$(( owner + (push > fair ? push : fair) ))
printf 'Owner=%d; RT/deadline push=%d; Fair=%d; peak entry frames=%d; budget=%d\n' \
    "$owner" "$push" "$fair" "$peak" "$budget"
(( peak <= budget ))
