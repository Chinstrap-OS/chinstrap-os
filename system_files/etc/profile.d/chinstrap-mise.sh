# Chinstrap OS user-space mise shims and local binary PATH integration.
# Keeps /usr immutable while exposing declarative per-project and global runtimes.

if [ -n "${HOME:-}" ]; then
    case ":${PATH}:" in
        *":${HOME}/.local/share/mise/shims:"*) ;;
        *) PATH="${HOME}/.local/share/mise/shims:${PATH}" ;;
    esac
    case ":${PATH}:" in
        *":${HOME}/.local/bin:"*) ;;
        *) PATH="${HOME}/.local/bin:${PATH}" ;;
    esac
    export PATH
fi
