#compdef svctrl
# SPDX-License-Identifier: GPL-3.0-or-later
# Zsh completion for svctrl. Installed to /usr/share/zsh/site-functions/_svctrl

_svctrl() {
    local -a commands mode
    commands=(
        'list:list all services'
        'status:details, dependencies and recent output'
        'start:start services and wait until ready'
        'stop:stop services and what needs them'
        'restart:stop and start again'
        'reload:re-read service files, or ask services to reload'
        'enable:start at boot or login'
        'disable:stop starting at boot or login'
        'logs:recent output'
        'timeline:when each service started'
        'edit:change a service file'
        'check:check service files for mistakes'
        'env:show the environment for services'
        'set-env:add or change variables'
        'unset-env:remove variables'
        'reboot:reboot the machine'
        'poweroff:power off the machine'
        'halt:halt the machine'
        'help:help'
    )
    (( ${words[(I)--user]} )) && mode=(--user)
    (( ${words[(I)--system]} )) && mode=(--system)

    local cmd i
    for (( i = 2; i < CURRENT; i++ )); do
        [[ ${words[i]} != -* ]] && { cmd=${words[i]}; break; }
    done
    if [[ -z $cmd ]]; then
        _alternative 'flags:flag:(--user --system)' 'commands:command:_describe -t commands command commands'
        return
    fi
    local -a names
    names=(${(f)"$(svctrl $mode _names 2>/dev/null)"})
    case $cmd in
        start|stop|restart) _alternative "services:service:compadd -a names" 'flags:flag:(--no-wait)' ;;
        enable|disable) _alternative "services:service:compadd -a names" 'flags:flag:(--now)' ;;
        logs) _alternative "services:service:compadd -a names" 'flags:flag:(-f -n)' ;;
        edit) _alternative "services:service:compadd -a names" 'flags:flag:(--full)' ;;
        status|reload|check) compadd -a names ;;
        help) compadd service-file ;;
    esac
}

_svctrl "$@"
