# shellcheck shell=sh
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
    ct_nl='
'
    ct_has_rl=0
    if command -v readlink >/dev/null 2>&1; then
        ct_has_rl=1
    fi
    printf 'CTCGPROBE 1\n'
    while :; do
        read -r ct_uptime </proc/uptime 2>/dev/null || ct_uptime=""
        printf '@T %s\n' "$ct_uptime"
        ct_host_ns=""
        if [ "$ct_has_rl" -eq 1 ]; then
            ct_host_ns=$(readlink /proc/1/ns/net 2>/dev/null) || ct_host_ns=""
            if [ -n "$ct_host_ns" ]; then
                printf 'N 1 %s\n' "$ct_host_ns"
            fi
        fi
        ct_seen_pids=" "
        set -- /dev/null /proc/net/dev
        for ct_d in \
            /sys/fs/cgroup/* \
            /sys/fs/cgroup/*/* \
            /sys/fs/cgroup/*/*/* \
            /sys/fs/cgroup/*/*/*/* \
            /sys/fs/cgroup/*/*/*/*/*
        do
            [ -d "$ct_d" ] && [ -f "$ct_d/cpu.stat" ] || continue
            # A newline in a name would split its `head` header (cgroupfs refuses one).
            case "$ct_d" in *"$ct_nl"*) continue ;; esac
            ct_pid=""
            if read -r ct_pid <"$ct_d/cgroup.procs" 2>/dev/null; then
                case "$ct_pid" in
                    ''|*[!0-9]*) ct_pid="" ;;
                    *)
                        case "$ct_seen_pids" in
                            *" $ct_pid "*) ;;
                            *)
                                ct_seen_pids="$ct_seen_pids$ct_pid "
                                if [ -n "$ct_host_ns" ]; then
                                    ct_ns=$(readlink "/proc/$ct_pid/ns/net" 2>/dev/null) || ct_ns=""
                                    if [ -n "$ct_ns" ]; then
                                        printf 'N %s %s\n' "$ct_pid" "$ct_ns"
                                    fi
                                fi
                                set -- "$@" "/proc/$ct_pid/net/dev"
                                ;;
                        esac
                        ;;
                esac
            fi
            set -- "$@" \
                "$ct_d/cpu.stat" \
                "$ct_d/memory.current" \
                "$ct_d/memory.stat" \
                "$ct_d/io.stat" \
                "$ct_d/pids.current" \
                "$ct_d/cgroup.procs"
        done
        printf '@F\n'
        # C locale: non-ASCII header paths come out as ASCII escapes, never as broken UTF-8.
        LC_ALL=C head -c 65536 "$@" 2>/dev/null
        printf '\n@E\n'
        [ "${CT_ONE_SHOT:-0}" = "1" ] && exit 0
        sleep "$CT_INTERVAL" || exit 0
    done
}
