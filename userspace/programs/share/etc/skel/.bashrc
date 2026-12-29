# What bash does in a shell with a prompt, after /etc/bash.bashrc.
case $- in
    *i*) ;;
    *) return 0 ;;
esac

# Add to the history, without lines that begin with a blank or repeat the one before.
shopt -s histappend
HISTCONTROL=ignoreboth
HISTSIZE=2000
HISTFILESIZE=4000

case ${TERM-dumb} in
    dumb) ;;
    *)
        PS1='\[\e[1;32m\]\u@\h\[\e[0m\]:\[\e[1;34m\]\w\[\e[0m\]\$ '
        eval "$(dircolors -b)"
        alias ls='ls --color=auto'
        alias grep='grep --color=auto'
        ;;
esac
alias ll='ls -l'
alias la='ls -A'
