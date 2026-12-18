pub mod model;
use keyloom::{Entity, Memory, Repository, Result, keys::Shards};
use model::{Index, Layout, Match, sample};

#[tokio::main]
async fn main() -> Result<()> {
    let repo = Repository::<Match, _>::new(Memory::default());
    let game = sample();
    repo.create(&game).await?;
    let mut current = repo.get(&game.key()?).await?.expect("just created");
    current.value.score += 1;
    repo.replace(&current).await?;
    println!("Match key {:?}, score updated", game.key()?);
    for layout in [Layout::Synthetic, Layout::Native] {
        for n in [1, 8] {
            let index = Index {
                layout,
                shards: Shards::new(n)?,
            };
            println!(
                "{:?} | {} query stream(s)",
                index.project(&game)?,
                index.queries(&game.group)?.len()
            );
        }
    }
    for n in [1, 4, 8, 16] {
        let shards = Shards::new(n)?;
        let mut counts = vec![0u32; n as usize];
        let mut single = counts.clone();
        for i in 0..100_000 {
            counts[shards.bucket(&format!("M-{i}"))? as usize] += 1;
            single[shards.bucket(&game.match_id)? as usize] += 1;
        }
        println!("{n:2} shards | distinct matches {counts:?} | one match {single:?}");
    }
    Ok(())
}
