# shellcheck shell=sh
{
    for ct_tool in awk head tr; do
        command -v "$ct_tool" >/dev/null 2>&1 || exit 1
    done
    : "${CT_INTERVAL:=2}"
    case "$CT_INTERVAL" in
        *.*)
            if ! sleep 0.01 >/dev/null 2>&1; then
                CT_INTERVAL="${CT_INTERVAL%%.*}"
                [ -n "$CT_INTERVAL" ] && [ "$CT_INTERVAL" -gt 0 ] 2>/dev/null || CT_INTERVAL=1
            fi
            ;;
    esac
    ct_hz=100
    ct_pg=4096
    if command -v getconf >/dev/null 2>&1; then
        ct_val=$(getconf CLK_TCK 2>/dev/null) && [ -n "$ct_val" ] && ct_hz="$ct_val"
        ct_val=$(getconf PAGESIZE 2>/dev/null) && [ -n "$ct_val" ] && ct_pg="$ct_val"
    fi
    # Short first gap so the consumer gets a CPU delta quickly after the scan starts.
    ct_gap="$CT_INTERVAL"
    case "$CT_INTERVAL" in
        0* | 1 | 1.*) ;;
        *) ct_gap=1 ;;
    esac
    # 256 slashes. In a path they make the header `head` prints for it longer than 256
    # bytes, so it cannot occur in the first 256 bytes of a command line.
    ct_long=////////////////
    ct_long=$ct_long$ct_long$ct_long$ct_long
    ct_long=$ct_long$ct_long$ct_long$ct_long
    # The first 256 bytes of each file behind its header, however long the command line
    # is (#0019). The final /dev/null closes the last one; the trailing newline keeps a
    # mid-line kill from joining the next header onto the previous command line (#0028).
    ct_head() {
        LC_ALL=C head -c 256 "$@" "/dev${ct_long}null" 2>/dev/null
        ct_rc=$?
        printf '\n'
        return "$ct_rc"
    }
    # One `head` for all command line files. On a node with so many processes that it
    # cannot be executed (E2BIG: status 126, or 2 in old dash), one per last digit of
    # the PID, or per last two. The shell splits by glob; "$@" grown file by file would
    # be slow (#0023, #0028).
    ct_cmdlines() {
        ct_head /proc$ct_long[0-9]*/cmdline
        ct_rc=$?
        [ "$ct_rc" -eq 126 ] || [ "$ct_rc" -eq 2 ] || return 0
        for ct_d in 0 1 2 3 4 5 6 7 8 9; do
            ct_head /proc$ct_long$ct_d/cmdline /proc$ct_long[0-9]*$ct_d/cmdline
            ct_rc=$?
            [ "$ct_rc" -eq 126 ] || [ "$ct_rc" -eq 2 ] || continue
            ct_head /proc$ct_long$ct_d/cmdline
            for ct_e in 0 1 2 3 4 5 6 7 8 9; do
                ct_head /proc$ct_long$ct_e$ct_d/cmdline \
                    /proc$ct_long[0-9]*$ct_e$ct_d/cmdline
            done
        done
    }
    printf 'CTPROCPROBE 2\n'
    while :; do
        # Any local user chooses the bytes of cmdline and comm, newlines included, so no
        # line may start with them. A header is a "==> " line longer than 256 bytes; awk
        # takes every other line after that of a cmdline file as its content, whatever it
        # looks like, and joins them.
        {
            printf '%s\n' /proc/[0-9]*
            ct_cmdlines | tr '\0' ' '
        } | LC_ALL=C awk -v hz="$ct_hz" -v pg="$ct_pg" '
        function flush_cmd() {
            if (cmd != "") printf "C %s\t%s\n", cmd_pid, cmd
            cmd = ""
            in_cmd = 0
        }
        BEGIN {
            if ((getline up < "/proc/uptime") > 0) {
                split(up, u, /[ \t]+/)
                printf "@T %s %s %s\n", u[1], hz, pg
            }
            close("/proc/uptime")
            while ((getline pw < "/etc/passwd") > 0) {
                split(pw, f, ":")
                if (f[1] != "" && f[3] ~ /^[0-9]+$/) {
                    printf "U %s %s\n", f[3], f[1]
                }
            }
            close("/etc/passwd")
        }
        length($0) > 256 && /^==> / {
            flush_cmd()
            # Only head writes such lines: its path is a cmdline file or /dev/null.
            if (match($2, /[0-9]+/)) {
                cmd_pid = substr($2, RSTART, RLENGTH)
                gap = ""
                in_cmd = 1
            }
            next
        }
        in_cmd {
            cmd = cmd gap $0
            gap = " "
            next
        }
        /^\/proc\/[0-9]+$/ {
            dir = $0
            sfile = dir "/stat"
            if ((getline stat_line < sfile) <= 0) {
                close(sfile)
                next
            }
            # comm may contain newlines: the whole file is one record.
            while ((getline more < sfile) > 0) stat_line = stat_line " " more
            close(sfile)
            found_uid = 0
            uid = 0
            ufile = dir "/status"
            while ((getline sl < ufile) > 0) {
                if (sl ~ /^Uid:[ \t]/) {
                    sub(/^Uid:[ \t]*/, "", sl)
                    split(sl, u, /[ \t]+/)
                    if (u[1] ~ /^[0-9]+$/) {
                        uid = u[1]
                        found_uid = 1
                    }
                    break
                }
            }
            close(ufile)
            if (!found_uid) next
            printf "P %s\t%s\n", uid, stat_line
            pid = dir
            sub(/^\/proc\//, "", pid)
            cfile = dir "/cgroup"
            while ((getline cl < cfile) > 0) {
                if (cl ~ /^0::/) {
                    sub(/^0::/, "", cl)
                    # The slash, which the client drops, keeps a final CR of the name
                    # from being taken for a line ending (#0015).
                    printf "G %s\t%s/\n", pid, cl
                    break
                }
            }
            close(cfile)
        }
        END { flush_cmd() }
        ' 2>/dev/null || exit 0
        printf '@E\n'
        sleep "$ct_gap" || exit 0
        ct_gap="$CT_INTERVAL"
    done
}
