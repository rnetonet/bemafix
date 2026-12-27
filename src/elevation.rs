//! Privilégio de administrador, exigido para mexer nas filas, no serviço e nas portas.

use windows::{
    Win32::UI::{
        Shell::{IsUserAnAdmin, ShellExecuteW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
    core::{HSTRING, PCWSTR, w},
};

/// Marca o processo reaberto. Se nem ele tiver privilégio (UAC desativado em conta comum),
/// evita reabrir o programa sem parar.
const RELAUNCHED: &str = "--elevated";

pub enum Elevation {
    Granted,
    /// Outro processo, com privilégio, assumiu; este deve sair.
    Relaunched,
    Denied,
}

/// Garante o privilégio, reabrindo o programa com o pedido do Windows (UAC) se preciso.
pub fn request() -> Elevation {
    if unsafe { IsUserAnAdmin() }.as_bool() {
        return Elevation::Granted;
    }
    let already_tried = std::env::args().any(|argument| argument == RELAUNCHED);
    if !already_tried && relaunch() {
        Elevation::Relaunched
    } else {
        Elevation::Denied
    }
}

pub const DENIED_MESSAGE: &str = "O BemaFix precisa de permissão de administrador para limpar as \
    filas, reiniciar o spooler e corrigir as portas das impressoras.\n\n\
    Abra o programa novamente e clique em \"Sim\" quando o Windows pedir permissão. Se for pedida \
    uma senha, chame o administrador deste computador.";

fn relaunch() -> bool {
    let Ok(program) = std::env::current_exe() else {
        return false;
    };
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            &HSTRING::from(program.as_path()),
            &HSTRING::from(RELAUNCHED),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Por convenção do ShellExecute, valores acima de 32 indicam sucesso.
    result.0 as usize > 32
}
