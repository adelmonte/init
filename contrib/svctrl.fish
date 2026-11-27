# SPDX-License-Identifier: GPL-3.0-or-later
# Fish completion for svctrl. Installed to /usr/share/fish/vendor_completions.d/svctrl.fish

function __svctrl_names
    set -l mode
    contains -- --user (commandline -opc); and set mode --user
    contains -- --system (commandline -opc); and set mode --system
    svctrl $mode _names 2>/dev/null
end

set -l cmds list status start stop restart reload enable disable logs timeline edit check env set-env unset-env reboot poweroff halt help
complete -c svctrl -f
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -l user -d 'your user services'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -l system -d 'system services'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a list -d 'list all services'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a status -d 'details and recent output'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a start -d 'start and wait until ready'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a stop -d 'stop, with what needs it'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a restart -d 'stop and start again'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a reload -d 're-read files, or ask services to reload'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a enable -d 'start at boot or login'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a disable -d "don't start at boot or login"
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a logs -d 'recent output'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a timeline -d 'when each service started'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a edit -d 'change a service file'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a check -d 'check service files'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a env -d 'environment for services'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a set-env -d 'add or change variables'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a unset-env -d 'remove variables'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a 'reboot poweroff halt'
complete -c svctrl -n "not __fish_seen_subcommand_from $cmds" -a help
complete -c svctrl -n "__fish_seen_subcommand_from status start stop restart reload enable disable logs edit check" -a '(__svctrl_names)'
complete -c svctrl -n "__fish_seen_subcommand_from start stop restart" -l no-wait -d "don't wait"
complete -c svctrl -n "__fish_seen_subcommand_from enable disable" -l now -d 'also start or stop now'
complete -c svctrl -n "__fish_seen_subcommand_from logs" -s f -d 'follow'
complete -c svctrl -n "__fish_seen_subcommand_from logs" -s n -d 'number of lines'
complete -c svctrl -n "__fish_seen_subcommand_from edit" -l full -d 'copy the whole file'
complete -c svctrl -n "__fish_seen_subcommand_from help" -a service-file
