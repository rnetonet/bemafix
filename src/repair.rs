//! O reparo em seis passos, relatando o andamento por eventos.

use std::collections::BTreeMap;

use crate::{
    bematech::model_number,
    ports::{self, Link, Port, Reading},
    service,
    spooler::{self, Printer, normalize_port},
};

/// Passos do reparo, na mesma ordem dos títulos em [`STEPS`].
#[derive(Clone, Copy, Debug)]
pub enum Step {
    List,
    Purge,
    Restart,
    Check,
    Fix,
    Report,
}

pub const STEPS: [&str; 6] = [
    "Listar impressoras Bematech",
    "Limpar as filas de impressão",
    "Reiniciar o spooler",
    "Verificar as portas",
    "Corrigir portas erradas",
    "Apresentar os resultados",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Fixed,
    Problem,
}

#[derive(Debug)]
pub struct PrinterResult {
    pub name: String,
    pub outcome: Outcome,
    pub summary: String,
    pub notes: Vec<String>,
}

#[derive(Debug)]
pub enum Event {
    Step {
        step: Step,
        state: StepState,
        detail: String,
    },
    /// Fração concluída, de 0 a 1.
    Progress(f32),
    Finished(Vec<PrinterResult>),
    /// O reparo parou antes do fim.
    Aborted(String),
}

/// Executa o reparo. Bloqueia por vários segundos: chame fora da thread da interface.
pub fn run(emit: &dyn Fn(Event)) {
    match (Repair { emit }).run() {
        Ok(results) => emit(Event::Finished(results)),
        Err(message) => emit(Event::Aborted(message)),
    }
}

struct Repair<'a> {
    emit: &'a dyn Fn(Event),
}

impl Repair<'_> {
    fn run(&self) -> Result<Vec<PrinterResult>, String> {
        self.begin(Step::List);
        // Com o spooler parado não dá nem para listar as impressoras.
        service::ensure_running().map_err(|error| {
            self.fail(
                Step::List,
                format!("O spooler não iniciou: {}", error.message()),
            )
        })?;
        let installed = spooler::printers().map_err(|error| {
            self.fail(Step::List, format!("Falha ao listar: {}", error.message()))
        })?;
        let (printers, others): (Vec<Printer>, Vec<Printer>) =
            installed.into_iter().partition(Printer::is_bematech);
        if printers.is_empty() {
            return Err(self.fail(
                Step::List,
                "Nenhuma impressora Bematech instalada neste computador.",
            ));
        }
        self.finish(
            Step::List,
            true,
            count(
                printers.len(),
                "impressora encontrada",
                "impressoras encontradas",
            ),
        );

        self.begin(Step::Purge);
        let jobs: u32 = printers.iter().map(|printer| printer.jobs).sum();
        let mut purge_failures = purge_all(&printers);
        let purged = purge_failures.is_empty();
        let detail = if purged {
            count(jobs as usize, "trabalho removido", "trabalhos removidos")
        } else {
            "nem todas as filas foram limpas".into()
        };
        self.finish(Step::Purge, purged, detail);

        self.begin(Step::Restart);
        service::restart().map_err(|error| {
            self.fail(
                Step::Restart,
                format!("Falha ao reiniciar: {}", error.message()),
            )
        })?;
        self.finish(Step::Restart, true, "serviço em execução");

        self.begin(Step::Check);
        let present = ports::discover().map_err(|error| {
            self.fail(
                Step::Check,
                format!("Falha ao ler as portas: {}", error.message()),
            )
        })?;
        let queues = self.check_queues(printers, &present);
        let candidates = self.find_candidates(&queues, &others, &present);
        let responding = queues
            .iter()
            .filter(|queue| matches!(queue.reading, Reading::Bematech { .. }))
            .count();
        self.finish(
            Step::Check,
            true,
            format!(
                "{responding} de {} respondendo na porta atual",
                queues.len()
            ),
        );

        self.begin(Step::Fix);
        let decisions = plan(&queues, &candidates);
        let mut results = Vec::new();
        for (queue, decision) in queues.iter().zip(decisions) {
            let mut result = apply(queue, decision);
            result
                .notes
                .extend(purge_failures.remove(&queue.printer.name));
            results.push(result);
        }
        let count_of = |outcome| {
            results
                .iter()
                .filter(|result| result.outcome == outcome)
                .count()
        };
        let (fixed, failed) = (count_of(Outcome::Fixed), count_of(Outcome::Problem));
        let detail = match (fixed, failed) {
            (0, 0) => "nenhuma correção necessária".into(),
            (0, _) => "nenhuma porta foi alterada".into(),
            (fixed, _) => count(fixed, "porta corrigida", "portas corrigidas"),
        };
        self.finish(Step::Fix, failed == 0, detail);

        self.begin(Step::Report);
        add_final_notes(&mut results);
        self.finish(Step::Report, true, "teste a impressão novamente");
        Ok(results)
    }

    /// Verifica a porta de cada fila, uma só vez por porta.
    fn check_queues(&self, printers: Vec<Printer>, present: &[Port]) -> Vec<Queue> {
        let mut readings: BTreeMap<String, Reading> = BTreeMap::new();
        let total = printers.len();
        printers
            .into_iter()
            .enumerate()
            .map(|(index, printer)| {
                self.step(
                    Step::Check,
                    StepState::Running,
                    format!("testando {}", printer.port),
                );
                let reading = readings
                    .entry(normalize_port(&printer.port))
                    .or_insert_with(|| ports::check_named(&printer.port, present))
                    .clone();
                self.progress(Step::Check, 0.5 * (index + 1) as f32 / total as f32);
                Queue { printer, reading }
            })
            .collect()
    }

    /// Procura Bematech em outras portas, só quando alguma fila precisa. Portas usadas por
    /// outras impressoras e COM Bluetooth não são tocadas.
    fn find_candidates(
        &self,
        queues: &[Queue],
        others: &[Printer],
        present: &[Port],
    ) -> Vec<Candidate> {
        if !queues.iter().any(Queue::needs_port) {
            return vec![];
        }
        let is_used = |port: &Port| {
            queues
                .iter()
                .map(|queue| &queue.printer)
                .chain(others)
                .flat_map(|printer| printer.port.split(','))
                .any(|used| normalize_port(used) == port.name)
        };
        let (serial, usb): (Vec<&Port>, Vec<&Port>) = present
            .iter()
            .filter(|port| matches!(port.link, Link::Serial | Link::Usb { .. }) && !is_used(port))
            .partition(|port| matches!(port.link, Link::Serial));

        let total = serial.len() + usb.len();
        let mut checked = 0;
        let mut candidates = Vec::new();
        let mut on_checked = |port: &Port, reading| {
            checked += 1;
            self.progress(Step::Check, 0.5 + 0.5 * checked as f32 / total as f32);
            if let Reading::Bematech { model, warnings } = reading {
                candidates.push(Candidate {
                    port: port.name.clone(),
                    model,
                    warnings,
                });
            }
        };

        if !serial.is_empty() {
            let names: Vec<&str> = serial.iter().map(|port| port.name.as_str()).collect();
            self.searching(&names.join(", "));
            ports::check_all(&serial, &mut on_checked);
        }
        // Só depois das seriais: a mesma impressora pode estar ligada pelos dois cabos.
        for port in usb {
            self.searching(&port.name);
            on_checked(port, ports::check(port));
        }
        candidates
    }

    fn searching(&self, ports: &str) {
        self.step(
            Step::Check,
            StepState::Running,
            format!("procurando em {ports}"),
        );
    }

    fn step(&self, step: Step, state: StepState, detail: impl Into<String>) {
        (self.emit)(Event::Step {
            step,
            state,
            detail: detail.into(),
        });
    }

    /// `fraction` é quanto do passo já foi feito, de 0 a 1.
    fn progress(&self, step: Step, fraction: f32) {
        let steps_done = step as usize as f32 + fraction;
        (self.emit)(Event::Progress(steps_done / STEPS.len() as f32));
    }

    fn begin(&self, step: Step) {
        self.step(step, StepState::Running, "");
    }

    fn finish(&self, step: Step, ok: bool, detail: impl Into<String>) {
        let state = if ok {
            StepState::Done
        } else {
            StepState::Failed
        };
        self.step(step, state, detail);
        self.progress(step, 1.0);
    }

    fn fail(&self, step: Step, message: impl Into<String>) -> String {
        self.step(step, StepState::Failed, "");
        message.into()
    }
}

/// Limpa as filas e devolve um aviso para cada impressora em que isso falhou.
fn purge_all(printers: &[Printer]) -> BTreeMap<String, String> {
    let mut failures = BTreeMap::new();
    for printer in printers {
        if let Err(error) = spooler::purge(&printer.name) {
            let note = format!("a fila não foi limpa: {}", error.message());
            failures.insert(printer.name.clone(), note);
        }
    }
    failures
}

#[derive(Debug)]
struct Queue {
    printer: Printer,
    reading: Reading,
}

impl Queue {
    /// A impressora comprovadamente não está na porta configurada. Porta ocupada ou sem
    /// verificação não conta: pode estar certa.
    fn needs_port(&self) -> bool {
        matches!(
            self.reading,
            Reading::Silent | Reading::Absent | Reading::Other(_)
        )
    }
}

/// Porta livre em que uma Bematech respondeu.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    port: String,
    model: String,
    warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Decision {
    /// Não trocar: a porta atual serve, ou não há outra para esta fila.
    Keep,
    Move(Candidate),
    /// Há impressoras em outras portas, mas não dá para saber qual é a desta fila.
    Ambiguous(Vec<String>),
}

/// Decide a porta de cada fila. Filas na mesma porta são a mesma impressora e mudam juntas.
/// Só há troca quando o par fila–porta é único; na dúvida, nada muda.
fn plan(queues: &[Queue], candidates: &[Candidate]) -> Vec<Decision> {
    let mut groups: BTreeMap<String, Vec<&Queue>> = BTreeMap::new();
    for queue in queues.iter().filter(|queue| queue.needs_port()) {
        groups
            .entry(normalize_port(&queue.printer.port))
            .or_default()
            .push(queue);
    }

    let fits = |group: &[&Queue], candidate: &Candidate| {
        let wanted = group.iter().find_map(|queue| {
            model_number(&queue.printer.driver).or_else(|| model_number(&queue.printer.name))
        });
        match (wanted, model_number(&candidate.model)) {
            (Some(wanted), Some(found)) => wanted == found,
            _ => true,
        }
    };

    let decide = |group: &[&Queue]| {
        let options: Vec<&Candidate> = candidates
            .iter()
            .filter(|candidate| fits(group, candidate))
            .collect();
        match options[..] {
            [] => Decision::Keep,
            [only] if groups.values().filter(|other| fits(other, only)).count() == 1 => {
                Decision::Move(only.clone())
            }
            _ => Decision::Ambiguous(options.iter().map(|option| option.port.clone()).collect()),
        }
    };

    queues
        .iter()
        .map(
            |queue| match groups.get(&normalize_port(&queue.printer.port)) {
                Some(group) => decide(group),
                None => Decision::Keep,
            },
        )
        .collect()
}

const NONE_ELSEWHERE: &str = "Nenhuma Bematech livre em outra porta. Confira cabo e energia.";

fn apply(queue: &Queue, decision: Decision) -> PrinterResult {
    let printer = &queue.printer;
    let port = printer.port.trim_end_matches(':');
    let mut notes = Vec::new();
    let (outcome, summary) = match decision {
        Decision::Move(candidate) => match move_to(printer, &candidate.port) {
            Ok(()) => {
                notes.extend(candidate.warnings);
                (
                    Outcome::Fixed,
                    format!("Porta corrigida de {port} para {}.", candidate.port),
                )
            }
            Err(error) => (
                Outcome::Problem,
                format!(
                    "A impressora está em {}, mas a troca falhou: {error}",
                    candidate.port
                ),
            ),
        },
        Decision::Ambiguous(options) => (
            Outcome::Problem,
            format!(
                "Não responde em {port}. Há Bematech em {}, mas não foi possível saber qual é \
                 esta. Deixe só uma ligada e teste novamente.",
                options.join(", ")
            ),
        ),
        Decision::Keep => match &queue.reading {
            Reading::Bematech { warnings, .. } => {
                notes.extend(warnings.iter().cloned());
                (Outcome::Ok, format!("Conectada e respondendo em {port}."))
            }
            Reading::Unidentified => {
                notes.push("o aparelho não se identificou como Bematech".into());
                (Outcome::Ok, format!("Há um aparelho conectado em {port}."))
            }
            Reading::Busy => (
                Outcome::Problem,
                format!("{port} está em uso por outro programa. Feche-o e teste novamente."),
            ),
            Reading::Unknown(reason) => (
                Outcome::Problem,
                format!("Não foi possível verificar {port}: {reason}."),
            ),
            Reading::Other(model) => (
                Outcome::Problem,
                format!("Em {port} há outra impressora ({model}). {NONE_ELSEWHERE}"),
            ),
            Reading::Absent => (
                Outcome::Problem,
                format!("Não há impressora conectada em {port}. {NONE_ELSEWHERE}"),
            ),
            Reading::Silent => (
                Outcome::Problem,
                format!("A impressora não responde em {port}. {NONE_ELSEWHERE}"),
            ),
        },
    };
    PrinterResult {
        name: printer.name.clone(),
        outcome,
        summary,
        notes,
    }
}

/// Troca a porta e confere no spooler se a mudança ficou gravada.
fn move_to(printer: &Printer, port: &str) -> Result<(), String> {
    spooler::set_port(&printer.name, port).map_err(|error| error.message())?;
    let saved = spooler::printers()
        .map_err(|error| error.message())?
        .into_iter()
        .any(|saved| saved.name == printer.name && normalize_port(&saved.port) == port);
    if saved {
        Ok(())
    } else {
        Err("o Windows não gravou a nova porta".into())
    }
}

/// Avisa sobre o que ainda impediria a impressão, segundo o spooler.
fn add_final_notes(results: &mut [PrinterResult]) {
    let Ok(printers) = spooler::printers() else {
        return;
    };
    for result in results {
        let Some(printer) = printers.iter().find(|printer| printer.name == result.name) else {
            continue;
        };
        if printer.paused {
            result.notes.push("a fila está pausada no Windows".into());
        }
        if printer.offline {
            result
                .notes
                .push("\"Usar impressora offline\" está marcado no Windows".into());
        }
        if printer.jobs > 0 {
            result.notes.push(count(
                printer.jobs as usize,
                "trabalho ainda na fila",
                "trabalhos ainda na fila",
            ));
        }
    }
}

fn count(amount: usize, one: &str, many: &str) -> String {
    format!("{amount} {}", if amount == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(name: &str, port: &str, reading: Reading) -> Queue {
        Queue {
            printer: Printer {
                name: name.into(),
                driver: name.into(),
                port: port.into(),
                jobs: 0,
                paused: false,
                offline: false,
            },
            reading,
        }
    }

    fn candidate(port: &str, model: &str) -> Candidate {
        Candidate {
            port: port.into(),
            model: model.into(),
            warnings: vec![],
        }
    }

    fn healthy() -> Reading {
        Reading::Bematech {
            model: "MP-4200 TH".into(),
            warnings: vec![],
        }
    }

    #[test]
    fn moves_the_only_lost_printer_to_the_only_match() {
        let found = candidate("COM5", "MP-4200 TH");
        let queues = [
            queue("MP-4200 TH", "COM3:", Reading::Absent),
            queue("MP-4200 TH (Cópia)", "com3:", Reading::Absent),
            queue("MP-2800 TH", "USB001", healthy()),
        ];
        assert_eq!(
            plan(&queues, std::slice::from_ref(&found)),
            [
                Decision::Move(found.clone()),
                Decision::Move(found),
                Decision::Keep
            ]
        );
    }

    #[test]
    fn pairs_printers_by_model() {
        let (a, b) = (
            candidate("COM5", "Bematech MP-2800 TH"),
            candidate("COM6", "MP-4200 TH"),
        );
        let queues = [
            queue("MP-4200 TH", "COM1:", Reading::Silent),
            queue("MP-2800 TH", "COM2:", Reading::Silent),
        ];
        assert_eq!(
            plan(&queues, &[a.clone(), b.clone()]),
            [Decision::Move(b), Decision::Move(a)]
        );
    }

    #[test]
    fn changes_nothing_when_ambiguous() {
        let two_ports = [
            candidate("COM5", "MP-4200 TH"),
            candidate("COM6", "MP-4200 TH"),
        ];
        let one_queue = [queue("MP-4200 TH", "COM1:", Reading::Silent)];
        assert!(matches!(
            plan(&one_queue, &two_ports)[..],
            [Decision::Ambiguous(_)]
        ));

        let two_queues = [
            queue("MP-4200 TH", "COM1:", Reading::Silent),
            queue("MP-4200 TH 2", "COM2:", Reading::Silent),
        ];
        assert!(matches!(
            plan(&two_queues, &two_ports[..1])[..],
            [Decision::Ambiguous(_), Decision::Ambiguous(_)]
        ));
    }

    #[test]
    fn never_moves_to_another_model_or_from_an_uncertain_port() {
        let other = [candidate("COM5", "MP-2800 TH")];
        let silent = [queue("MP-4200 TH", "COM1:", Reading::Silent)];
        assert_eq!(plan(&silent, &other), [Decision::Keep]);

        let same = [candidate("COM5", "MP-4200 TH")];
        for reading in [
            Reading::Busy,
            Reading::Unidentified,
            Reading::Unknown("?".into()),
        ] {
            assert_eq!(
                plan(&[queue("MP-4200 TH", "COM1:", reading)], &same),
                [Decision::Keep]
            );
        }
    }
}
