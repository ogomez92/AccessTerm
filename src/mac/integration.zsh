# Written by AccessTerm on every launch. Edits here are overwritten -- edit your own
# .zshrc instead, which runs as usual before any of this takes effect.
#
# zsh reads this file first because AccessTerm starts it with ZDOTDIR pointing here. ZDOTDIR
# goes back to what it was straight away, so everything else zsh reads is your own.

typeset -g _accessterm_dir="$ZDOTDIR"
if (( ${+ACCESSTERM_USER_ZDOTDIR} )); then
    export ZDOTDIR="$ACCESSTERM_USER_ZDOTDIR"
    unset ACCESSTERM_USER_ZDOTDIR
else
    unset ZDOTDIR
fi
[[ -r "${ZDOTDIR-$HOME}/.zshenv" ]] && source "${ZDOTDIR-$HOME}/.zshenv"

if [[ -o interactive ]]; then
    # The rest waits for the first prompt, when your own files have set everything up.
    _accessterm_init() {
        emulate -L zsh
        precmd_functions=(${precmd_functions:#_accessterm_init})
        typeset -gi _accessterm_running=0
        typeset -ga _accessterm_matches=()

        # Nothing drawn that is not output or typed: no suggestions after the cursor, no mark
        # after output that does not end its line.
        typeset -g _ZSH_AUTOSUGGEST_DISABLED=1
        typeset -g PROMPT_EOL_MARK=''

        if (( ! $+functions[_main_complete] )); then
            autoload -Uz compinit && compinit -i -d "$_accessterm_dir/zcompdump"
        fi
        zle -C _accessterm_gather complete-word _accessterm_gather
        zle -N _accessterm_tab
        local keymap
        for keymap in main emacs viins; do
            bindkey -M $keymap '^I' _accessterm_tab
        done

        precmd_functions+=(_accessterm_precmd)
        preexec_functions+=(_accessterm_preexec)
        _accessterm_precmd
    }

    # Before each prompt: D with the exit code of the command that just finished, if one ran;
    # the folder, for a new tab that starts where this one is; and the prompt itself, whatever
    # your theme made it, between the A and B markers.
    _accessterm_precmd() {
        local code=$?
        emulate -L zsh
        local out=''
        (( _accessterm_running )) && out=$'\e]133;D;'$code$'\a'
        _accessterm_running=0
        print -rn -- "$out"$'\e]9;9;'"$PWD"$'\a' >$TTY
        # A prompt on the right would be read as part of the line.
        RPS1=''
        [[ $PS1 == *$'\e]133;A\a'* ]] || PS1=$'%{\e]133;A\a%}'"$PS1"$'%{\e]133;B\a%}'
    }

    # C, when a command starts running, on the row below the one it was typed on.
    _accessterm_preexec() {
        _accessterm_running=1
        print -n '\e]133;C\a' >$TTY
    }

    # Tab: completes the line at the cursor, reports it (OSC 7770: the cursor, the line, and
    # the possibilities, base64 encoded) and empties it here, so it goes on in AccessTerm's
    # command line instead of staying where no screen reader reviews it.
    _accessterm_tab() {
        setopt localoptions nobeep nolistbeep noautomenu nomenucomplete nobashautolist noksharrays noshwordsplit
        zle _accessterm_gather
        local -aU found
        found=("${_accessterm_matches[@]}")
        (( $#found > 1 )) || found=()
        # AccessTerm counts the cursor in UTF-16 units, where an emoji is two.
        local -i at=$CURSOR
        local c
        for c in ${(s::)LBUFFER}; do
            (( #c > 65535 )) && (( at++ ))
        done
        local line="$(print -rn -- "$BUFFER" | /usr/bin/base64)"
        local list="$(print -rn -- "${(F)found[1,200]}" | /usr/bin/base64)"
        print -rn -- $'\e]7770;'"$at;${line//$'\n'/};${list//$'\n'/}"$'\a' >$TTY
        BUFFER=''
    }

    # zsh's own completion, noting what it finds instead of listing it, and putting in as much
    # as all the possibilities share.
    _accessterm_gather() {
        _accessterm_matches=()
        functions[compadd]=$functions[_accessterm_compadd]
        {
            _main_complete
        } always {
            unfunction compadd
        }
        compstate[list]=''
        compstate[insert]=unambiguous
    }

    # Stands in for compadd, which every completion function adds its possibilities with. With
    # -O, -A or -D they are being asked about, not added.
    _accessterm_compadd() {
        local __accessterm_word
        local -a __accessterm_found
        local -i __accessterm_at=1 __accessterm_asks=0
        while (( __accessterm_at <= $# )); do
            __accessterm_word=$argv[__accessterm_at]
            [[ $__accessterm_word == -?* && $__accessterm_word != -- ]] || break
            __accessterm_word=${__accessterm_word#-}
            while [[ -n $__accessterm_word ]]; do
                case $__accessterm_word[1] in
                    ([OAD]) __accessterm_asks=1; break 2 ;;
                    # These take a value: the rest of this word, or the next one.
                    ([PSpsiIWdJVXxrRMFE])
                        (( $#__accessterm_word == 1 )) && (( __accessterm_at++ ))
                        break ;;
                    (o) [[ $argv[__accessterm_at+1] == (match|nosort|numeric|reverse)* ]] && (( __accessterm_at++ )) ;;
                esac
                __accessterm_word=$__accessterm_word[2,-1]
            done
            (( __accessterm_at++ ))
        done
        if (( ! __accessterm_asks )); then
            builtin compadd -O __accessterm_found "$@"
            _accessterm_matches+=("${__accessterm_found[@]}")
        fi
        builtin compadd "$@"
    }

    typeset -ga precmd_functions preexec_functions
    precmd_functions+=(_accessterm_init)
fi
