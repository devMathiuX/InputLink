# The rule file is gone on erase ($1 = 0): reload udev.
if [ "$1" = "0" ] && command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger --subsystem-match=input --subsystem-match=misc --action=change 2>/dev/null || true
fi
