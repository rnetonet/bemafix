//! Protocolo de status das impressoras Bematech.
//!
//! Referência: "MP-4200 TH Programmer's Manual", comandos `ENQ`, `GS F8h 1` e `DLE EOT n`.

use std::{io, time::Duration};

const ENQ: &[u8] = &[0x05];
const DLE_EOT_PRINTER: &[u8] = &[0x10, 0x04, 0x01];
const EXTENDED_STATUS: &[u8] = &[0x1D, 0xF8, 0x31];
const REPLY_TIMEOUT: Duration = Duration::from_millis(600);

/// Canal de bytes com a impressora (serial, USB ou rede).
pub trait Transport {
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Lê até `max` bytes; devolve menos (ou nenhum) se o prazo acabar.
    fn receive(&mut self, max: usize, timeout: Duration) -> io::Result<Vec<u8>>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// Ninguém respondeu.
    None,
    /// Algo respondeu, mas sem a assinatura do status estendido da Bematech.
    /// Modelos antigos respondem assim, e outros aparelhos seriais também.
    Unidentified,
    /// Status estendido válido, com os avisos que ele traz (sem papel, tampa aberta...).
    Bematech { warnings: Vec<String> },
}

/// Pergunta o status à impressora.
///
/// `known_bematech` indica que o fabricante já é conhecido. Nesse caso o status estendido é
/// pedido primeiro, porque a MP-4000 TH só promete responder ao `ENQ` pela serial. Nos demais,
/// ele só é enviado depois de alguma resposta, para que um aparelho mudo não receba nada além de
/// caracteres de controle.
pub fn query(transport: &mut dyn Transport, known_bematech: bool) -> io::Result<Reply> {
    if known_bematech && let Some(warnings) = extended_status(transport)? {
        return Ok(Reply::Bematech { warnings });
    }
    if !answers(transport, ENQ, is_enq_reply)?
        && !answers(transport, DLE_EOT_PRINTER, is_dle_eot_reply)?
    {
        return Ok(Reply::None);
    }
    if !known_bematech && let Some(warnings) = extended_status(transport)? {
        return Ok(Reply::Bematech { warnings });
    }
    Ok(Reply::Unidentified)
}

fn extended_status(transport: &mut dyn Transport) -> io::Result<Option<Vec<String>>> {
    transport.send(EXTENDED_STATUS)?;
    let bytes = transport.receive(5, REPLY_TIMEOUT)?;
    Ok(parse_extended(&bytes))
}

fn answers(
    transport: &mut dyn Transport,
    command: &[u8],
    is_valid: fn(u8) -> bool,
) -> io::Result<bool> {
    transport.send(command)?;
    let reply = transport.receive(1, REPLY_TIMEOUT)?;
    Ok(reply.first().is_some_and(|byte| is_valid(*byte)))
}

/// Os bits 6 e 7 do status `ENQ` são sempre zero.
fn is_enq_reply(byte: u8) -> bool {
    byte & 0xC0 == 0
}

/// Em `DLE EOT 1`, os bits 0 e 7 são sempre zero e os bits 1 e 4 são sempre um.
fn is_dle_eot_reply(byte: u8) -> bool {
    byte & 0x93 == 0x12
}

/// Valida os bits fixos dos cinco bytes e extrai os avisos.
fn parse_extended(bytes: &[u8]) -> Option<Vec<String>> {
    let &[printer, offline, error, head, firmware] = bytes else {
        return None;
    };
    let signature_ok = printer & 0x83 == 0x80
        && offline & 0x09 == 0x01
        && error & 0x93 == 0x90
        && head & 0xBB == 0x91
        && firmware & 0x80 == 0;
    if !signature_ok {
        return None;
    }

    let has = |byte: u8, bit: u8| byte & (1 << bit) != 0;
    let checks = [
        (has(printer, 3), "off-line"),
        (!has(offline, 7), "tampa aberta"),
        (has(offline, 2) || has(offline, 5), "sem papel"),
        (has(offline, 1), "papel acabando"),
        (has(error, 3), "erro na guilhotina"),
        (has(error, 5), "erro não recuperável"),
        (has(error, 6), "erro recuperável"),
        (has(head, 2), "cabeça de impressão superaquecida"),
    ];
    Some(
        checks
            .into_iter()
            .filter(|(active, _)| *active)
            .map(|(_, text)| text.to_string())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEALTHY: [u8; 5] = [0x90, 0x81, 0x90, 0x91, 0x10];

    /// Impressora simulada: devolve uma resposta fixa para cada comando.
    struct Fake {
        replies: Vec<(&'static [u8], Vec<u8>)>,
        pending: Vec<u8>,
        sent: Vec<Vec<u8>>,
    }

    impl Fake {
        fn new(replies: Vec<(&'static [u8], Vec<u8>)>) -> Self {
            Self {
                replies,
                pending: vec![],
                sent: vec![],
            }
        }
    }

    impl Transport for Fake {
        fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.sent.push(bytes.to_vec());
            if let Some((_, reply)) = self.replies.iter().find(|(command, _)| *command == bytes) {
                self.pending.extend(reply);
            }
            Ok(())
        }
        fn receive(&mut self, max: usize, _: Duration) -> io::Result<Vec<u8>> {
            let count = max.min(self.pending.len());
            Ok(self.pending.drain(..count).collect())
        }
    }

    #[test]
    fn healthy_printer_has_no_warnings() {
        let mut fake = Fake::new(vec![(ENQ, vec![0x09]), (EXTENDED_STATUS, HEALTHY.to_vec())]);
        assert_eq!(
            query(&mut fake, false).unwrap(),
            Reply::Bematech { warnings: vec![] }
        );
    }

    #[test]
    fn falls_back_to_esc_pos() {
        let mut fake = Fake::new(vec![
            (DLE_EOT_PRINTER, vec![0x12]),
            (EXTENDED_STATUS, HEALTHY.to_vec()),
        ]);
        assert!(matches!(
            query(&mut fake, false).unwrap(),
            Reply::Bematech { .. }
        ));
    }

    #[test]
    fn silent_device_never_gets_the_extended_command() {
        let mut fake = Fake::new(vec![]);
        assert_eq!(query(&mut fake, false).unwrap(), Reply::None);
        assert!(!fake.sent.iter().any(|sent| sent == EXTENDED_STATUS));
    }

    #[test]
    fn known_bematech_is_found_without_answering_enq() {
        let replies = || vec![(EXTENDED_STATUS, HEALTHY.to_vec())];
        assert_eq!(
            query(&mut Fake::new(replies()), true).unwrap(),
            Reply::Bematech { warnings: vec![] }
        );
        assert_eq!(
            query(&mut Fake::new(replies()), false).unwrap(),
            Reply::None
        );
    }

    #[test]
    fn known_bematech_without_extended_status_still_answers() {
        let mut fake = Fake::new(vec![(ENQ, vec![0x09])]);
        assert_eq!(query(&mut fake, true).unwrap(), Reply::Unidentified);
    }

    #[test]
    fn loopback_is_not_identified_as_bematech() {
        let mut fake = Fake::new(vec![
            (ENQ, ENQ.to_vec()),
            (EXTENDED_STATUS, EXTENDED_STATUS.to_vec()),
        ]);
        assert_eq!(query(&mut fake, false).unwrap(), Reply::Unidentified);
    }

    #[test]
    fn reports_paper_out_and_open_cover() {
        let bytes = [0x98, 0x25, 0x90, 0x91, 0x10];
        assert_eq!(
            parse_extended(&bytes).unwrap(),
            ["off-line", "tampa aberta", "sem papel"]
        );
    }
}
