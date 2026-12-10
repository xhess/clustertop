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
    # No `exec` may exceed the kernel's argument limit, 128 KiB at its lowest, so `head`
    # gets the files in batches (#0023). A batch ends after the cgroup that brings it to
    # this many characters (up to 4 bytes each), pointers included.
    ct_batch=12000
    # The next part of one `head` listing, which the caller started: separated as `head`
    # separates files, also after a file without a final newline.
    ct_head() {
        printf '\n'
        # C locale: non-ASCII header paths come out as ASCII escapes, never as broken UTF-8.
        LC_ALL=C head -c 65536 "$@" 2>/dev/null
    }
    # `ct_walk netns` prints the `N` lines, `ct_walk files` the files of all cgroups.
    ct_walk() {
        ct_pass=$1
        set --
        ct_len=0
        ct_seen_pids=" "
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
            if read -r ct_pid 2>/dev/null <"$ct_d/cgroup.procs"; then
                case "$ct_pid" in
                    ''|*[!0-9]*) ct_pid="" ;;
                    *)
                        case "$ct_seen_pids" in
                            *" $ct_pid "*) ;;
                            *)
                                ct_seen_pids="$ct_seen_pids$ct_pid "
                                if [ "$ct_pass" = files ]; then
                                    set -- "$@" "/proc/$ct_pid/net/dev"
                                else
                                    ct_ns=$(readlink "/proc/$ct_pid/ns/net" 2>/dev/null) || ct_ns=""
                                    if [ -n "$ct_ns" ]; then
                                        printf 'N %s %s\n' "$ct_pid" "$ct_ns"
                                    fi
                                fi
                                ;;
                        esac
                        ;;
                esac
            fi
            [ "$ct_pass" = files ] || continue
            set -- "$@" \
                "$ct_d/cpu.stat" \
                "$ct_d/memory.current" \
                "$ct_d/memory.stat" \
                "$ct_d/io.stat" \
                "$ct_d/pids.current" \
                "$ct_d/cgroup.procs"
            ct_len=$((ct_len + 6 * (${#ct_d} + 24)))
            if [ "$ct_len" -ge "$ct_batch" ]; then
                ct_head "$@"
                set --
                ct_len=0
            fi
        done
        [ "$#" -eq 0 ] || ct_head "$@"
    }
    printf 'CTCGPROBE 1\n'
    while :; do
        read -r ct_uptime 2>/dev/null </proc/uptime || ct_uptime=""
        printf '@T %s\n' "$ct_uptime"
        ct_host_ns=""
        if [ "$ct_has_rl" -eq 1 ]; then
            ct_host_ns=$(readlink /proc/1/ns/net 2>/dev/null) || ct_host_ns=""
        fi
        # All `N` lines precede the files: a walk of its own, only where the host
        # namespace is readable. A cgroup that appears or changes its first PID between
        # the two walks has no `N` line for that tick and resolves on the next (#0028).
        if [ -n "$ct_host_ns" ]; then
            printf 'N 1 %s\n' "$ct_host_ns"
            ct_walk netns
        fi
        printf '@F\n'
        # The host counters on their own, so that no failing batch takes them along.
        LC_ALL=C head -c 65536 /dev/null /proc/net/dev 2>/dev/null
        ct_walk files
        printf '\n@E\n'
        [ "${CT_ONE_SHOT:-0}" = "1" ] && exit 0
        sleep "$CT_INTERVAL" || exit 0
    done
}
