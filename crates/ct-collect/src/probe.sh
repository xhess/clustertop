{
    : "${CT_INTERVAL:=2}"
    case "$CT_INTERVAL" in
        *.*)
            if ! sleep 0.01 >/dev/null 2>&1; then
                CT_INTERVAL="${CT_INTERVAL%%.*}"
                [ -n "$CT_INTERVAL" ] && [ "$CT_INTERVAL" -gt 0 ] 2>/dev/null || CT_INTERVAL=1
            fi
            ;;
    esac
    printf 'CTPROBE 1\n'
    while :; do
        read -r ct_uptime </proc/uptime 2>/dev/null || ct_uptime=""
        printf '@T %s\n' "$ct_uptime"
        head -c 65536 /proc/uptime /proc/stat /proc/meminfo /proc/loadavg /proc/net/dev /proc/diskstats /proc/sys/kernel/osrelease 2>/dev/null
        printf '\n@E\n'
        sleep "$CT_INTERVAL" || exit 0
    done
}
