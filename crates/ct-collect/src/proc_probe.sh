# shellcheck shell=sh
{
    for ct_tool in awk grep tr; do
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
    # The first 256 lines of each command line file, behind its path.
    ct_grep() {
        LC_ALL=C grep -a -H -m 256 '' "$@" 2>/dev/null
    }
    # One `grep` for all files. On a node with so many processes that it cannot be
    # executed (status 126: the kernel's argument limit), batches of 500 (#0023). Not
    # always batches: growing "$@" file by file is slow in some shells.
    ct_cmdlines() {
        ct_grep /dev/null /proc/[0-9]*/cmdline
        [ "$?" -ge 126 ] || return 0
        set -- /dev/null
        for ct_p in /proc/[0-9]*; do
            set -- "$@" "$ct_p/cmdline"
            [ "$#" -gt 500 ] || continue
            ct_grep "$@"
            set -- /dev/null
        done
        ct_grep "$@"
    }
    printf 'CTPROCPROBE 2\n'
    while :; do
        # Any local user chooses the bytes of cmdline and comm, newlines included, so no
        # line may start with them. grep prefixes every line of every cmdline with its
        # path; awk joins the lines of a file again (first 256 bytes). Those span at most
        # 256 lines, so -m stops a flood of newlines before each one gets a prefix.
        {
            printf '%s\n' /proc/[0-9]*
            ct_cmdlines | tr '\0' ' '
        } | LC_ALL=C awk -v hz="$ct_hz" -v pg="$ct_pg" '
        function flush_cmd() {
            if (cmd_pid != "") printf "C %s\t%s\n", cmd_pid, cmd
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
        /^\/proc\/[0-9]+\/cmdline:/ {
            match($0, /^\/proc\/[0-9]+/)
            pid = substr($0, 7, RLENGTH - 6)
            if (pid != cmd_pid) {
                flush_cmd()
                cmd_pid = pid
                cmd = ""
                sep = ""
                used = 0
            }
            seg = substr($0, index($0, ":") + 1)
            if (used < 256) cmd = cmd sep substr(seg, 1, 256 - used)
            used += length(seg) + 1
            sep = " "
            next
        }
        {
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
                    printf "G %s\t%s\n", pid, cl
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
