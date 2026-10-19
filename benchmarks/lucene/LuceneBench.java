import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import org.apache.lucene.analysis.TokenStream;
import org.apache.lucene.analysis.tokenattributes.CharTermAttribute;
import org.apache.lucene.document.*;
import org.apache.lucene.index.*;
import org.apache.lucene.search.*;
import org.apache.lucene.store.*;

/** DocId-only comparison: no scoring, query cache, stored fields or text retrieval. */
public final class LuceneBench {
    static volatile long sink;
    static final FieldType DOCS = new FieldType();
    static { DOCS.setTokenized(true); DOCS.setIndexOptions(IndexOptions.DOCS); DOCS.setOmitNorms(true); DOCS.freeze(); }
    static final class Tokens extends TokenStream {
        final CharTermAttribute term = addAttribute(CharTermAttribute.class);
        final String[] values; int pos;
        Tokens(String[] values) { this.values=values; }
        @Override public void reset() throws IOException { super.reset(); pos=0; }
        @Override public boolean incrementToken() { if(pos==values.length)return false;clearAttributes();term.append(values[pos++]);return true; }
    }
    static String[] field(DataInputStream in) throws IOException {
        int n=in.readInt();if(n<0||n>10_000_000)throw new IOException("invalid token count");
        String[] out=new String[n];
        for(int i=0;i<n;i++){int len=in.readInt();if(len<0||len>32766)throw new IOException("invalid token length");byte[] bytes=new byte[len];in.readFully(bytes);out[i]=new String(bytes,StandardCharsets.UTF_8);}
        return out;
    }
    static void index(Path input, Path destination) throws Exception {
        Files.createDirectory(destination);long start=System.nanoTime();int count=0;
        try(var in=new DataInputStream(new BufferedInputStream(Files.newInputStream(input),1<<20));var ids=new DataOutputStream(new BufferedOutputStream(Files.newOutputStream(destination.resolve("external-ids.bin")))) ;var dir=FSDirectory.open(destination)) {
            byte[] magic=new byte[8];in.readFully(magic);if(!Arrays.equals(magic,"L0TOK001".getBytes(StandardCharsets.US_ASCII)))throw new IOException("bad token stream");
            IndexWriterConfig config=new IndexWriterConfig().setOpenMode(IndexWriterConfig.OpenMode.CREATE).setRAMBufferSizeMB(256).setUseCompoundFile(false).setIndexSort(new Sort(new SortField("source_order",SortField.Type.LONG)));
            try(var writer=new IndexWriter(dir,config)){
                while(true){int first=in.read();if(first<0)break;long id=first;for(int b=1;b<8;b++)id=(id<<8)|in.readUnsignedByte();
                    Document doc=new Document();doc.add(new NumericDocValuesField("source_order",count));doc.add(new Field("title",new Tokens(field(in)),DOCS));doc.add(new Field("content",new Tokens(field(in)),DOCS));
                    writer.addDocument(doc);ids.writeLong(id);count++;if(count%10000==0)System.err.println("indexed "+count+" documents");
                }
                long mergeStart=System.nanoTime();writer.forceMerge(1);writer.commit();
                System.err.printf(Locale.ROOT,"forceMerge/commit %.3fs%n",(System.nanoTime()-mergeStart)/1e9);
            }
        }
        System.err.printf(Locale.ROOT,"index complete: %d documents, %.3fs%n",count,(System.nanoTime()-start)/1e9);
    }
    record Case(String name,int limit,Query query) {}
    static List<Case> cases(Path path) throws IOException {
        List<Case> out=new ArrayList<>();
        for(String line:Files.readAllLines(path)){if(line.isBlank()||line.startsWith("#"))continue;String[] parts=line.split("\t");Deque<Query> stack=new ArrayDeque<>();
            for(String word:parts[2].split(" +")){if(word.equals("&")||word.equals("|")){Query r=stack.pop(),l=stack.pop();var occur=word.equals("&")?BooleanClause.Occur.MUST:BooleanClause.Occur.SHOULD;stack.push(new BooleanQuery.Builder().add(l,occur).add(r,occur).build());}else{String[] term=word.split(":",2);stack.push(new TermQuery(new Term(term[0],term[1])));}}
            if(stack.size()!=1)throw new IOException("invalid query");out.add(new Case(parts[0],Integer.parseInt(parts[1]),stack.pop()));
        }return out;
    }
    static long[] run(Weight weight,List<LeafReaderContext> leaves,long[] ids,int limit) throws IOException {
        long count=0,hash=0;
        outer: for(var leaf:leaves){Scorer scorer=weight.scorer(leaf);if(scorer==null)continue;var two=scorer.twoPhaseIterator();DocIdSetIterator it=two==null?scorer.iterator():TwoPhaseIterator.asDocIdSetIterator(two);
            for(int doc=it.nextDoc();doc!=DocIdSetIterator.NO_MORE_DOCS;doc=it.nextDoc()){count++;hash=hash*31+ids[leaf.docBase+doc];if(limit>0&&count>=limit)break outer;}
        }sink=hash;return new long[]{count,hash};
    }
    // Optional measurement gating; outside per-query timing.
    static void profilePhase(String command) throws IOException {
        String control=System.getenv("BENCH_PERF_CONTROL");
        if(control!=null) {
            try(var out=new FileOutputStream(control)) { out.write((command+"\n").getBytes(StandardCharsets.US_ASCII)); }
            try(var ack=new BufferedReader(new FileReader(System.getenv("BENCH_PERF_ACK")))) {
                if(!"ack".equals(ack.readLine()))throw new IOException("unexpected perf acknowledgement");
            }
        }
        System.err.println("PROFILE_PHASE "+command);
    }
    static void bench(Path index,Path queries,int warmup,int rounds,String[] threadArgs) throws Exception {
        long opening=System.nanoTime();
        try(var dir=FSDirectory.open(index);var reader=DirectoryReader.open(dir)) {
            if(reader.hasDeletions())throw new IOException("benchmark requires no deletions");
            // Segment merges may otherwise reorder documents, breaking source-ID limits.
            for(var leaf:reader.leaves()){var order=DocValues.getNumeric(leaf.reader(),"source_order");for(int doc=0;doc<leaf.reader().maxDoc();doc++)if(!order.advanceExact(doc)||order.longValue()!=leaf.docBase+doc)throw new IOException("index must be merged and sorted in source order");}
            long[] ids=new long[reader.maxDoc()];try(var input=new DataInputStream(new BufferedInputStream(Files.newInputStream(index.resolve("external-ids.bin"))))){for(int i=0;i<ids.length;i++)ids[i]=input.readLong();if(input.read()!=-1)throw new IOException("ID map length mismatch");}
            System.err.printf(Locale.ROOT,"opened Lucene: %.3fs, %d docs, %d segments, %s, Java %s%n",(System.nanoTime()-opening)/1e9,reader.numDocs(),reader.leaves().size(),dir.getClass().getSimpleName(),System.getProperty("java.version"));
            var cases=cases(queries);
            if(threadArgs==null) { runBench(reader,ids,cases,warmup,rounds,null); }
            else {
                System.load(System.getenv("BENCH_AFFINITY"));
                String[] cpus=threadArgs[5].split(",");
                List<Thread> workers=new ArrayList<>();
                for(int i=0;i<cpus.length;i++){
                    int id=i,cpu=Integer.parseInt(cpus[i]);
                    var files=new WorkerFiles(threadArgs[6]+"-w"+id,threadArgs[7]+"/order-"+id+".txt",threadArgs[8]);
                    Thread thread=new Thread(()->{
                        try { pinCpu(cpu);runBench(reader,ids,cases,warmup,rounds,files); }
                        catch(Throwable failure){failure.printStackTrace();System.exit(1);}
                    },"query-worker-"+id);
                    workers.add(thread);thread.start();
                }
                for(Thread worker:workers)worker.join();
            }
        }
    }
    record WorkerFiles(String prefix,String order,String go) {}
    static native void pinCpu(int cpu);
    static String setting(String name,WorkerFiles worker) {
        if(worker==null)return System.getenv(name);
        return switch(name) {
            case "BENCH_ORDER" -> worker.order();
            case "BENCH_READY" -> worker.prefix()+".ready";
            case "BENCH_GO" -> worker.go();
            case "BENCH_METRICS" -> worker.prefix()+".metrics.json";
            default -> null;
        };
    }
    static void runBench(DirectoryReader reader,long[] ids,List<Case> cases,int warmup,int rounds,WorkerFiles worker) throws Exception {
            var searcher=new IndexSearcher(reader);searcher.setQueryCache(null);var weights=new ArrayList<Weight>();
            for(var c:cases)weights.add(searcher.createWeight(searcher.rewrite(c.query()),ScoreMode.COMPLETE_NO_SCORES,1));
            int[] order=null;
            if(setting("BENCH_ORDER",worker)!=null) {
                order=Arrays.stream(Files.readString(Path.of(setting("BENCH_ORDER",worker))).trim().split("\\s+")).mapToInt(Integer::parseInt).toArray();
                if(order.length!=(warmup+rounds)*cases.size())throw new IOException("invalid schedule length");
                for(int i:order)if(i<0||i>=cases.size())throw new IOException("invalid schedule index");
            }
            long measuredStart=0,startUnixMs=0;
            long[][] times=new long[cases.size()][rounds],checks=new long[cases.size()][];
            for(int round=0;round<warmup+rounds;round++){if(round==warmup){
                if(setting("BENCH_READY",worker)!=null){
                    Files.writeString(Path.of(setting("BENCH_READY",worker)),"ready");
                    while(!Files.exists(Path.of(setting("BENCH_GO",worker))))Thread.sleep(10);
                }
                profilePhase("enable");startUnixMs=System.currentTimeMillis();measuredStart=System.nanoTime();
            }for(int j=0;j<cases.size();j++){int i=order==null?(j+round)%cases.size():order[round*cases.size()+j];long start=System.nanoTime();long[] result=run(weights.get(i),reader.leaves(),ids,cases.get(i).limit());long ns=System.nanoTime()-start;
                if(checks[i]!=null&&!Arrays.equals(checks[i],result))throw new AssertionError("unstable results");checks[i]=result;if(round>=warmup)times[i][round-warmup]=ns;
            }
            }
            long elapsedNs=System.nanoTime()-measuredStart;
            if(setting("BENCH_METRICS",worker)!=null)Files.writeString(Path.of(setting("BENCH_METRICS",worker)),
                "{\"start_unix_ms\":"+startUnixMs+",\"elapsed_ns\":"+elapsedNs+",\"requests\":"+(rounds*cases.size())+"}");
            profilePhase("disable");
            try(var out=worker==null?new PrintStream(new FilterOutputStream(System.out){@Override public void close() throws IOException {flush();}}):new PrintStream(worker.prefix()+".jsonl")) {
            for(int i=0;i<cases.size();i++){long[] sorted=times[i].clone();Arrays.sort(sorted);out.printf(Locale.ROOT,"{\"engine\":\"lucene\",\"name\":\"%s\",\"count\":%d,\"hash\":\"%s\",\"median_ns\":%d,\"p95_ns\":%d,\"samples_ns\":%s,\"warmup\":%d,\"rounds\":%d}%n",cases.get(i).name(),checks[i][0],Long.toUnsignedString(checks[i][1]),sorted[rounds/2],sorted[(rounds-1)*95/100],Arrays.toString(times[i]),warmup,rounds);}
            }
    }
    public static void main(String[] args) throws Exception {
        if(args.length<3)throw new IllegalArgumentException("index TOKENS NEW_DIRECTORY | bench INDEX QUERIES [WARMUP ROUNDS]");
        switch(args[0]){case "index" -> index(Path.of(args[1]),Path.of(args[2]));case "bench", "threads" -> bench(Path.of(args[1]),Path.of(args[2]),args.length>3?Integer.parseInt(args[3]):100,args.length>4?Integer.parseInt(args[4]):100,args[0].equals("threads")?args:null);default -> throw new IllegalArgumentException(args[0]);}
    }
}
