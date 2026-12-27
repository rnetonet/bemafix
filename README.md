# BemaFix

Programa para Windows que diagnostica e corrige impressoras Bematech que pararam de imprimir.

Com um clique, ele:

1. lista as impressoras Bematech instaladas;
2. limpa as filas de impressão;
3. reinicia o spooler do Windows;
4. verifica em que porta cada impressora está e se ela responde;
5. troca a porta, se a impressora estiver em outra;
6. mostra o resultado e pede um novo teste de impressão.

> **Atenção:** todos os documentos pendentes nas filas das impressoras Bematech são apagados, e o
> reinício do spooler interrompe por alguns segundos a impressão em todas as impressoras do PC.

## Como usar

1. Baixe o `bemafix.exe` na [página de releases](https://github.com/rnetonet/bemafix/releases/latest).
2. Abra o arquivo e clique em **Sim** quando o Windows pedir permissão de administrador.
3. Clique no botão e aguarde o resultado.

Não precisa de instalação. Requer Windows 10 ou 11 de 64 bits.

O executável não tem assinatura digital, e por isso o Windows pode mostrar o aviso "O Windows
protegeu o computador". Para continuar, clique em **Mais informações** e em **Executar assim
mesmo**. O arquivo `bemafix.exe.sha256`, na mesma página, permite conferir o download:

```powershell
Get-FileHash bemafix.exe
```

## Desenvolvimento

Requer Rust estável e as ferramentas de C++ do Visual Studio.

```powershell
cargo test
cargo build --release   # gera target\release\bemafix.exe
```

Para publicar uma versão, atualize `version` no `Cargo.toml`, rode `cargo check` para atualizar o
`Cargo.lock`, faça o commit e envie a tag correspondente:

```powershell
git tag v0.1.1
git push origin main v0.1.1
```

O GitHub Actions verifica, compila e publica o release.
