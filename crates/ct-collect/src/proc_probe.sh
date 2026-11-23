# shellcheck shell=sh
{
    command -v awk >/dev/null 2>&1 || exit 1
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
    printf 'CTPROCPROBE 1\n'
    while :; do
        printf '%s\n' /proc/[0-9]* | LC_ALL=C awk -v hz="$ct_hz" -v pg="$ct_pg" '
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
        {
            dir = $0
            sfile = dir "/stat"
            if ((getline stat_line < sfile) <= 0) {
                close(sfile)
                next
            }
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
        ' 2>/dev/null || exit 0
        printf '@C\n'
        head -c 256 /dev/null /proc/[0-9]*/cmdline 2>/dev/null | tr '\0' ' '
        printf '\n@E\n'
        sleep "$ct_gap" || exit 0
        ct_gap="$CT_INTERVAL"
    done
}
