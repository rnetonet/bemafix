//! Apoio às chamadas Win32.

use windows::{
    Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW},
    core::{HSTRING, Result, w},
};

/// Mostra um erro em uma caixa de mensagem: a versão final não tem terminal.
pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("BemaFix"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        )
    };
}

/// Faz a dupla chamada usual do Windows: descobre o tamanho e depois lê. O buffer é de `u64`
/// para garantir o alinhamento das estruturas.
pub fn read_buffer(
    mut call: impl FnMut(Option<&mut [u8]>, &mut u32, &mut u32) -> Result<()>,
) -> Result<(Vec<u64>, usize)> {
    let (mut needed, mut count) = (0, 0);
    let first = call(None, &mut needed, &mut count);
    if needed == 0 {
        return first.map(|()| (Vec::new(), 0));
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: a fatia cobre exatamente a memória do vetor.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast(), buffer.len() * 8) };
    call(Some(bytes), &mut needed, &mut count)?;
    Ok((buffer, count as usize))
}
