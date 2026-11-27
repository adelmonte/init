# SPDX-License-Identifier: GPL-3.0-or-later
# Bash completion for svctrl. Installed to /usr/share/bash-completion/completions/svctrl
_svctrl() {
    local cur=${COMP_WORDS[COMP_CWORD]} cmd="" w mode=""
    local commands="list status start stop restart reload enable disable logs timeline edit check env set-env unset-env reboot poweroff halt help"
    for w in "${COMP_WORDS[@]:1:COMP_CWORD-1}"; do
        case $w in
            --user|--system) mode=$w ;;
            -*) ;;
            *) [ -z "$cmd" ] && cmd=$w ;;
        esac
    done
    if [ -z "$cmd" ]; then
        COMPREPLY=($(compgen -W "$commands --user --system" -- "$cur"))
        return
    fi
    local names
    case $cmd in
        status|start|stop|restart|reload|enable|disable|logs|edit|check)
            names=$(svctrl $mode _names 2>/dev/null)
            case $cmd in
                start|stop|restart) COMPREPLY=($(compgen -W "$names --no-wait" -- "$cur")) ;;
                enable|disable) COMPREPLY=($(compgen -W "$names --now" -- "$cur")) ;;
                logs) COMPREPLY=($(compgen -W "$names -f -n" -- "$cur")) ;;
                edit) COMPREPLY=($(compgen -W "$names --full" -- "$cur")) ;;
                *) COMPREPLY=($(compgen -W "$names" -- "$cur")) ;;
            esac ;;
        help) COMPREPLY=($(compgen -W "service-file" -- "$cur")) ;;
    esac
}
complete -F _svctrl svctrl
