# What a login shell of sh and bash does after /etc/profile.
for folder in "$HOME/bin" "$HOME/.local/bin"; do
    if [ -d "$folder" ]; then PATH=$folder:$PATH; fi
done
unset folder

if [ -n "${BASH-}" ] && [ -r "$HOME/.bashrc" ]; then
    . "$HOME/.bashrc"
fi
