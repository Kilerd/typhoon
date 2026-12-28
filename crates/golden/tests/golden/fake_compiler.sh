#!/bin/sh
# Stands in for a compiler in the harness's own checks. `#check` lines of the
# file it is given are what `check` does; `#build` lines are what `build` does
# besides writing the `#run` lines to a script, the "program" it builds.
lines() {
    sed -n "s/^#$1 //p" "$2"
}

case $1 in
check)
    eval "$(lines check "$2")"
    ;;
build)
    [ "$3" = -o ] && [ "$#" -eq 4 ] || exit 64
    eval "$(lines build "$2")"
    {
        echo '#!/bin/sh'
        echo "runtime_lib='$TYPHOON_RUNTIME_LIB'"
        lines run "$2"
    } > "$4" && chmod +x "$4"
    ;;
*)
    exit 64
    ;;
esac
